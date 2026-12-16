//! Synchronous C operations; runtime-disabled builds retain unsupported symbols.
#![cfg_attr(
    not(feature = "runtime"),
    allow(unused_imports, unused_variables, dead_code)
)]
use crate::{
    api,
    budget::{Budget, Reservation, global_bytes},
    callback, input,
    registry::{Kind, Registry},
    status,
    types::*,
    wire,
};
use reyin_model::{Error, ErrorCode};
use std::{
    ffi::c_char,
    sync::{Arc, OnceLock},
    time::Duration,
};
static HANDLES: OnceLock<Registry> = OnceLock::new();
fn handles() -> &'static Registry {
    HANDLES.get_or_init(Registry::default)
}
fn invalid() -> Error {
    Error::new(ErrorCode::EInvalidDocument, "invalid FFI argument")
}
macro_rules! runtime {
    ($body:block) => {{
        #[cfg(feature = "runtime")]
        {
            $body
        }
        #[cfg(not(feature = "runtime"))]
        {
            Err(Error::unsupported("FFI runtime feature"))
        }
    }};
}
/// # Safety
/// A nonnull aligned slot must be valid writable pointer storage for this call.
unsafe fn reset<T>(out: *mut *mut T) -> Result<(), Error> {
    if out.is_null() || !out.is_aligned() {
        return Err(invalid());
    }
    // SAFETY: caller supplies aligned writable output storage; input pointers
    // never alias it under the exported function's immutable-input contract.
    unsafe { out.write(std::ptr::null_mut()) };
    Ok(())
}
#[cfg(feature = "runtime")]
struct Printer {
    owner: usize,
    manager: Arc<crate::runtime::Manager>,
    id: reyin::PrinterId,
    _id_bytes: Reservation,
}
#[cfg(feature = "runtime")]
struct Job {
    manager: Arc<crate::runtime::Manager>,
    id: reyin::JobId,
}
#[cfg(feature = "runtime")]
#[cfg(feature = "host-ble")]
pub(crate) fn host_manager(
    token: *mut ReyinManager,
) -> Result<Arc<crate::runtime::Manager>, Error> {
    handles().get::<crate::runtime::Manager>(token.addr(), Kind::Manager)
}
#[cfg(feature = "runtime")]
fn manager(token: *mut ReyinManager) -> Result<Arc<crate::runtime::Manager>, Error> {
    #[cfg(feature = "host-ble")]
    if crate::host_guard::active() {
        return Err(Error::retryable(
            ErrorCode::ETransportBusy,
            "FFI host dispatch cannot call this API",
        ));
    }
    let manager = handles().get::<crate::runtime::Manager>(token.addr(), Kind::Manager)?;
    manager.ensure_open()?;
    Ok(manager)
}
#[cfg(feature = "runtime")]
fn printer(token: *mut ReyinPrinter) -> Result<Arc<Printer>, Error> {
    #[cfg(feature = "host-ble")]
    if crate::host_guard::active() {
        return Err(Error::retryable(
            ErrorCode::ETransportBusy,
            "FFI host dispatch cannot call this API",
        ));
    }
    let printer = handles().get::<Printer>(token.addr(), Kind::Printer)?;
    printer.manager.ensure_open()?;
    Ok(printer)
}
#[cfg(feature = "runtime")]
fn job(token: *mut ReyinJob) -> Result<Arc<Job>, Error> {
    #[cfg(feature = "host-ble")]
    if crate::host_guard::active() {
        return Err(Error::retryable(
            ErrorCode::ETransportBusy,
            "FFI host dispatch cannot call this API",
        ));
    }
    let job = handles().get::<Job>(token.addr(), Kind::Job)?;
    job.manager.ensure_open()?;
    Ok(job)
}
#[cfg(feature = "runtime")]
unsafe fn emit<T: serde::Serialize + ?Sized>(
    value: &T,
    budget: &Budget,
    out: *mut *mut c_char,
) -> Result<(), Error> {
    let json = wire::encode(value, budget)?;
    let pointer = api::strings().insert(json.text()?, budget)?;
    // SAFETY: caller reset/validated writable output storage before any work.
    unsafe { out.write(pointer) };
    Ok(())
}
#[cfg(feature = "runtime")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    data_dir: String,
    mode: Mode,
    /// PDF input: off by default, so the manager refuses PDF jobs. When true,
    /// PDFs render in `pdf_worker` if it is set, else with hayro in-process
    /// (no sandbox either way).
    #[serde(default)]
    pdf_input: bool,
    /// Optional hardened PDF worker executable (spawned with
    /// `--pdf-worker --pdf-engine hayro`). Needs `pdf_input: true` (set without
    /// it, the config is refused with `EUnsupportedOption`) and a build with
    /// `pdf-worker` (without the feature a set field is rejected).
    #[serde(default)]
    pdf_worker: Option<String>,
}
#[cfg(feature = "runtime")]
impl wire::FixedInput for Config {}

/// The backend for `pdf_input: true`: the worker child when the caller named
/// one (and the build has `pdf-worker`), otherwise hayro in-process.
#[cfg(feature = "runtime")]
fn pdf_backend(worker: Option<String>) -> Arc<dyn reyin::pdf::PdfBackend> {
    #[cfg(feature = "pdf-worker")]
    if let Some(worker) = worker {
        let spawn = move || {
            let mut command = std::process::Command::new(&worker);
            command.args(["--pdf-worker", "--pdf-engine", "hayro"]);
            command
        };
        return Arc::new(reyin::pdf::worker::WorkerBackend::new(spawn));
    }
    #[cfg(not(feature = "pdf-worker"))]
    let _ = worker;
    Arc::new(reyin::pdf::hayro::HayroBackend)
}

#[cfg(feature = "runtime")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AddManualRequest {
    address: reyin::DeviceAddress,
    profile_id: String,
}

#[cfg(feature = "runtime")]
impl wire::FixedInput for AddManualRequest {}
#[cfg(feature = "runtime")]
#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    System,
    Simulator,
    HostBle,
}
#[cfg(feature = "runtime")]
#[allow(unreachable_code, unused_mut, unused_variables, unused_assignments)]
fn create(config: &input::Input, budget: &Budget) -> Result<Arc<crate::runtime::Manager>, Error> {
    let config = wire::parse_fixed::<Config>(config, budget)?;
    if config.value.data_dir.is_empty() || config.value.data_dir.contains('\0') {
        return Err(invalid());
    }
    #[cfg(feature = "host-ble")]
    let mut host_bridge = None;
    #[cfg(feature = "host-ble")]
    let _ = host_bridge.as_ref();
    let mut builder = reyin::Manager::builder();
    match config.value.mode {
        Mode::System => {
            #[cfg(feature = "system")]
            {
                builder = reyin::manager();
            }
            #[cfg(not(feature = "system"))]
            {
                return Err(Error::unsupported("FFI system mode"));
            }
        }
        Mode::Simulator => {
            #[cfg(feature = "sim")]
            {
                let device = reyin::sim::SimDevice::new(
                    reyin::sim::Emulator::Zpl,
                    "zebra-zd421-203",
                    "ffi-simulator",
                );
                let provider = reyin::sim::SimProvider::new();
                provider.add(device);
                builder = builder.transport(Arc::new(provider));
                for driver in reyin::Drivers::all() {
                    builder = builder.driver(driver);
                }
            }
            #[cfg(not(feature = "sim"))]
            {
                return Err(Error::unsupported("FFI simulator mode"));
            }
        }
        Mode::HostBle => {
            #[cfg(feature = "host-ble")]
            {
                let bridge =
                    crate::host_bridge::Bridge::new(Budget::new(global_bytes(), 128 * 1024 * 1024));
                let adapter = crate::host_ble::Adapter::new(bridge.clone());
                let backend = reyin_transport_ble::HostBackend::new(Arc::new(adapter));
                let provider = reyin_transport_ble::BleProvider::with_backend(Arc::new(backend));
                builder = builder.transport(Arc::new(provider));
                for driver in reyin::Drivers::all() {
                    builder = builder.driver(driver);
                }
                host_bridge = Some(bridge);
            }
            #[cfg(not(feature = "host-ble"))]
            {
                return Err(Error::unsupported("FFI host BLE mode"));
            }
        }
    }
    if let Some(worker) = &config.value.pdf_worker
        && (worker.trim().is_empty() || worker.contains('\0'))
    {
        return Err(invalid());
    }
    #[cfg(not(feature = "pdf-worker"))]
    if config.value.pdf_worker.is_some() {
        return Err(Error::unsupported("FFI pdf_worker (build with pdf-worker)"));
    }
    // A worker with PDF input off would be silently unused; say so instead.
    if config.value.pdf_worker.is_some() && !config.value.pdf_input {
        return Err(Error::new(
            ErrorCode::EUnsupportedOption,
            "pdf_worker needs \"pdf_input\": true (PDF input is off by default, AR-1)",
        ));
    }
    let builder = if config.value.pdf_input {
        builder.pdf_backend(pdf_backend(config.value.pdf_worker.clone()))
    } else {
        builder
    };
    let builder = builder.data_dir(&config.value.data_dir);
    #[cfg(feature = "host-ble")]
    {
        match host_bridge {
            Some(bridge) => crate::runtime::Manager::from_builder_with_bridge(builder, bridge),
            None => crate::runtime::Manager::from_builder(builder),
        }
    }
    #[cfg(not(feature = "host-ble"))]
    {
        crate::runtime::Manager::from_builder(builder)
    }
}
/// Construct a manager from length-delimited config JSON; clears out on error.
/// # Safety
/// Nonnull out is valid aligned writable storage. Config supplies len readable
/// immutable bytes, disjoint from out, until return. Runtime-disabled returns12.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_new_n(
    config: *const c_char,
    len: usize,
    out: *mut *mut ReyinManager,
) -> i32 {
    status::boundary(|| {
        #[cfg(feature = "host-ble")]
        if crate::host_guard::active() {
            return Err(Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI host dispatch cannot create a manager",
            ));
        }
        // SAFETY: forwarded caller output contract; null/unaligned is rejected.
        unsafe { reset(out) }?;
        runtime!({
            let budget = Budget::new(global_bytes(), 128 * 1024 * 1024);
            // SAFETY: caller supplies accepted immutable config range.
            let config = unsafe { input::copy_text(config.cast(), len, 64 * 1024, &budget) }?;
            let slot = handles().reserve(Kind::Manager, None)?;
            let state = create(&config, &budget)?;
            let id = slot.publish(state)?;
            // SAFETY: output was reset and is valid writable storage.
            unsafe { out.write(std::ptr::without_provenance_mut(id)) };
            Ok(())
        })
    })
}
/// Construct a manager from NUL-terminated UTF8 config JSON.
/// # Safety
/// Out is aligned writable storage; config remains immutable/readable through
/// its first NUL or65537bytes, whichever is shorter, disjoint from out.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_new(
    config: *const c_char,
    out: *mut *mut ReyinManager,
) -> i32 {
    status::boundary(|| {
        #[cfg(feature = "host-ble")]
        if crate::host_guard::active() {
            return Err(Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI host dispatch cannot create a manager",
            ));
        }
        // SAFETY: forwarded caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let budget = Budget::new(global_bytes(), 128 * 1024 * 1024);
            // SAFETY: caller supplies bounded readable immutable C string.
            let config = unsafe { input::copy_c_text(config.cast(), 64 * 1024, &budget) }?;
            let slot = handles().reserve(Kind::Manager, None)?;
            let id = slot.publish(create(&config, &budget)?)?;
            // SAFETY: caller output slot was reset/validated.
            unsafe { out.write(std::ptr::without_provenance_mut(id)) };
            Ok(())
        })
    })
}
/// Invalidate manager and child tokens, then join core/operation cleanup.
/// Callback/worker reentry returns busy before invalidation. Unknown tokens return14.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_manager_free(token: *mut ReyinManager) -> i32 {
    status::boundary(|| {
        runtime!({
            if callback::active() {
                return Err(Error::retryable(
                    ErrorCode::ETransportBusy,
                    "FFI callback cannot free a manager",
                ));
            }
            #[cfg(feature = "host-ble")]
            if crate::host_guard::active() {
                return Err(Error::retryable(
                    ErrorCode::ETransportBusy,
                    "FFI host dispatch cannot free a manager",
                ));
            }
            let state = handles().get::<crate::runtime::Manager>(token.addr(), Kind::Manager)?;
            state.can_close()?;
            let removed = handles().remove_manager_parking::<crate::runtime::Manager>(
                token.addr(),
                |manager| {
                    #[cfg(feature = "host-ble")]
                    if let Some(bridge) = manager.host_bridge() {
                        // Enter closing before the parked entry is visible so no
                        // notification or ordinary adapter work is admitted
                        // after public invalidation.
                        bridge.begin_close();
                        crate::host_parking::park(token.addr(), bridge);
                    }
                    #[cfg(not(feature = "host-ble"))]
                    let _ = manager;
                },
            )?;
            for child in &removed.children {
                if let Some(sub) = child.downcast_ref::<Subscription>() {
                    sub.worker.request_stop();
                }
            }
            let mut result = status::contain(|| removed.manager.close()).unwrap_or_else(|()| {
                Err(Error::new(
                    ErrorCode::EInternal,
                    "FFI manager cleanup panicked",
                ))
            });
            // Explicitly join even when another concurrent unsubscribe retains an Arc.
            // Release core waits first, including callback-internal synchronous calls.
            for child in &removed.children {
                if let Some(sub) = child.downcast_ref::<Subscription>() {
                    let joined = sub.worker.stop();
                    if result.is_ok() {
                        result = joined;
                    }
                }
            }
            drop(removed.children);
            #[cfg(feature = "host-ble")]
            crate::host_parking::unpark(token.addr());
            result
        })
    })
}
#[cfg(feature = "runtime")]
struct Subscription {
    owner: usize,
    worker: crate::subscription::Worker,
}
/// Admit an event subscription. Nonzero return leaves out zero and invokes nothing.
/// A closed/lagged subscription keeps its count until unsubscribe or manager free.
/// # Safety
/// Out is aligned writable u64 storage. Userdata remains valid and synchronized
/// until successful unsubscribe/free; callback must not unwind and must return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_subscribe(
    token: *mut ReyinManager,
    function: ReyinCallback,
    user: *mut std::ffi::c_void,
    out: *mut u64,
) -> i32 {
    status::boundary(|| {
        if out.is_null() || !out.is_aligned() {
            return Err(invalid());
        }
        // SAFETY: caller supplies aligned writable u64 output storage.
        unsafe { out.write(0) };
        runtime!({
            let state = manager(token)?;
            let quota = state.subscription_permit()?;
            let slot = handles().reserve(Kind::Subscription, Some(token.addr()))?;
            let public_id = u64::try_from(slot.id()).map_err(|_| invalid())?;
            let invocation = crate::completion::Invocation::new(function, user, &state.bytes)?;
            let source = state.engine.events_cancellable()?;
            let worker = crate::subscription::Worker::start(
                Box::new(source),
                invocation,
                state.closing(),
                state.resident(),
                quota,
            )?;
            let sub = Arc::new(Subscription {
                owner: token.addr(),
                worker,
            });
            let id = slot.publish(sub.clone())?;
            if let Err(error) = sub.worker.activate() {
                let _ = sub.worker.stop();
                let _ = handles().remove::<Subscription>(id, Kind::Subscription);
                return Err(error);
            }
            // Activation is the last fallible step. Accepted concurrent free may
            // invalidate this token, but always joins the published worker.
            // SAFETY: caller retains output storage through this call.
            unsafe { out.write(public_id) };
            Ok(())
        })
    })
}
/// Join a subscription before invalidating its token. Callback reentry is busy.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_manager_unsubscribe(token: *mut ReyinManager, id: u64) -> i32 {
    status::boundary(|| {
        runtime!({
            if callback::active() {
                return Err(Error::retryable(
                    ErrorCode::ETransportBusy,
                    "FFI callback cannot unsubscribe",
                ));
            }
            let _state = manager(token)?;
            let id = usize::try_from(id).map_err(|_| invalid())?;
            let sub = handles().get::<Subscription>(id, Kind::Subscription)?;
            if sub.owner != token.addr() {
                return Err(invalid());
            }
            let result = sub.worker.stop();
            // Join first so a concurrent manager free either sees this worker or
            // knows it is already quiescent. Registry destruction stays outside locks.
            let removed = handles().remove::<Subscription>(id, Kind::Subscription);
            result.and(removed.map(|_| ()))
        })
    })
}
/// Discover enabled providers and return an owned JSON array, at most256items.
/// # Safety
/// Out must be aligned writable storage. Free returned JSON with reyin_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_discover_sync(
    token: *mut ReyinManager,
    timeout_ms: u32,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: forwarded writable output contract.
        unsafe { reset(out) }?;
        runtime!({
            if timeout_ms > 30000 {
                return Err(invalid());
            }
            let state = manager(token)?;
            let printers = state
                .engine
                .discover(Duration::from_millis(u64::from(timeout_ms)))?;
            if printers.len() > 256 {
                return Err(Error::new(
                    ErrorCode::EDocumentTooLarge,
                    "FFI discovery result exceeds limit",
                ));
            }
            // SAFETY: output storage was validated/reset before discovery.
            unsafe { emit(&wire::Printers(&printers), &state.bytes, out) }
        })
    })
}
/// List printers known to the journal, at most 256 (no discovery).
/// # Safety
/// Out is aligned writable storage. Free returned JSON with reyin_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_printers_sync(
    token: *mut ReyinManager,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: forwarded writable output contract.
        unsafe { reset(out) }?;
        runtime!({
            let state = manager(token)?;
            let printers = state.engine.printers()?;
            if printers.len() > 256 {
                return Err(Error::new(
                    ErrorCode::EDocumentTooLarge,
                    "FFI printer list exceeds limit",
                ));
            }
            // SAFETY: output storage was validated/reset before the call.
            unsafe { emit(&wire::Printers(&printers), &state.bytes, out) }
        })
    })
}
/// Add a manually configured printer and return its PrinterInfo JSON.
/// # Safety
/// Out is aligned writable storage; request is NUL-terminated JSON.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_add_manual_sync(
    token: *mut ReyinManager,
    request: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: forwarded writable output contract.
        unsafe { reset(out) }?;
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies readable NUL-terminated JSON.
            let request = unsafe { input::copy_c_text(request.cast(), 64 * 1024, &state.bytes) }?;
            let request = wire::parse_fixed::<AddManualRequest>(&request, &state.bytes)?;
            if request.value.profile_id.is_empty() {
                return Err(invalid());
            }
            let info = state
                .engine
                .add_manual(request.value.address, &request.value.profile_id)?;
            // SAFETY: output storage was validated/reset before the call.
            unsafe { emit(&wire::PrinterView(&info), &state.bytes, out) }
        })
    })
}
/// Forget a printer and its queued jobs.
/// # Safety
/// Id is NUL-terminated UTF8; no output pointer is touched.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_forget_sync(
    token: *mut ReyinManager,
    id: *const c_char,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies readable NUL-terminated id.
            let id = unsafe { input::copy_c_text(id.cast(), 4096, &state.bytes) }?;
            let id = reyin::PrinterId(id.text()?.to_owned());
            let known = state.engine.printers()?.iter().any(|p| p.id == id);
            if !known {
                return Err(Error::new(ErrorCode::EPrinterNotFound, "no such printer"));
            }
            state.engine.forget(&id)?;
            Ok(())
        })
    })
}
/// Resolve one printer by a length-delimited raw UTF8 ID (not JSON).
/// # Safety
/// Out is aligned writable storage; id supplies len immutable readable bytes,
/// disjoint from out. Tokens are opaque and never dereferenced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_printer_n(
    token: *mut ReyinManager,
    id: *const c_char,
    len: usize,
    out: *mut *mut ReyinPrinter,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies accepted immutable ID range.
            let input = unsafe { input::copy_text(id.cast(), len, 4096, &state.bytes) }?;
            let charge = state.bytes.reserve(input.bytes().len())?;
            let id = reyin::PrinterId(input.text()?.to_owned());
            let slot = handles().reserve(Kind::Printer, Some(token.addr()))?;
            state.engine.printer(&id)?;
            let id = slot.publish(Arc::new(Printer {
                owner: token.addr(),
                manager: state,
                id,
                _id_bytes: charge,
            }))?;
            // SAFETY: output slot validated/reset before lookup.
            unsafe { out.write(std::ptr::without_provenance_mut(id)) };
            Ok(())
        })
    })
}
/// Resolve a printer using a NUL-terminated ID of at most4096bytes.
/// # Safety
/// Out is aligned writable storage; id remains immutable/readable through its
/// first NUL or4097bytes, whichever is shorter, disjoint from out.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_printer(
    token: *mut ReyinManager,
    id: *const c_char,
    out: *mut *mut ReyinPrinter,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies accepted immutable C string.
            let input = unsafe { input::copy_c_text(id.cast(), 4096, &state.bytes) }?;
            let charge = state.bytes.reserve(input.bytes().len())?;
            let id = reyin::PrinterId(input.text()?.to_owned());
            let slot = handles().reserve(Kind::Printer, Some(token.addr()))?;
            state.engine.printer(&id)?;
            let id = slot.publish(Arc::new(Printer {
                owner: token.addr(),
                manager: state,
                id,
                _id_bytes: charge,
            }))?;
            // SAFETY: output slot was validated/reset.
            unsafe { out.write(std::ptr::without_provenance_mut(id)) };
            Ok(())
        })
    })
}
/// Release a printer token; accepted operations retain their own state.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_printer_free(token: *mut ReyinPrinter) -> i32 {
    status::boundary(|| {
        runtime!({
            handles().remove::<Printer>(token.addr(), Kind::Printer)?;
            Ok(())
        })
    })
}
/// Return owned capability JSON.
/// # Safety
/// Out must be aligned writable storage; free its result with reyin_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_capabilities_json(
    token: *mut ReyinPrinter,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let p = printer(token)?;
            let caps = p.manager.engine.printer(&p.id)?.capabilities()?;
            // SAFETY: output storage validated/reset.
            unsafe { emit(&caps, &p.manager.bytes, out) }
        })
    })
}
/// Return owned current status JSON.
/// # Safety
/// Out must be aligned writable storage; free its result with reyin_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_status_sync(
    token: *mut ReyinPrinter,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let p = printer(token)?;
            let state = p.manager.engine.printer(&p.id)?.status()?;
            // SAFETY: output storage validated/reset.
            unsafe { emit(&state, &p.manager.bytes, out) }
        })
    })
}
/// Submit byte-format data and return an owned job token.
/// # Safety
/// Out is aligned writable storage. Descriptor/options are immutable C strings
/// through NUL or1048577bytes; data supplies len immutable readable bytes (null
/// only for zero len). All input ranges are disjoint from out until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_submit_sync(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    data: *const u8,
    len: usize,
    options: *const c_char,
    out: *mut *mut ReyinJob,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller guarantees bounded readable immutable C strings.
            let descriptor =
                unsafe { input::copy_c_text(descriptor.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            // SAFETY: caller guarantees bounded readable immutable options.
            let options =
                unsafe { input::copy_c_text(options.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            // SAFETY: caller supplies the readable immutable byte range.
            let id = unsafe { submit_bytes(&p, &descriptor, data, len, &options) }?;
            // SAFETY: output slot was validated/reset.
            unsafe { out.write(std::ptr::without_provenance_mut(id)) };
            Ok(())
        })
    })
}
/// Submit with explicit lengths for both JSON text arguments.
/// # Safety
/// Out is aligned writable storage. Descriptor/options supply their specified
/// immutable readable UTF8 ranges; data supplies len readable immutable bytes
/// (null only at zero len). All input ranges are disjoint from out until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_submit_sync_n(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    descriptor_len: usize,
    data: *const u8,
    len: usize,
    options: *const c_char,
    options_len: usize,
    out: *mut *mut ReyinJob,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller supplies aligned writable output storage.
        unsafe { reset(out) }?;
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies immutable readable descriptor bytes.
            let descriptor = unsafe {
                input::copy_text(
                    descriptor.cast(),
                    descriptor_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            // SAFETY: caller supplies immutable readable options bytes.
            let options = unsafe {
                input::copy_text(
                    options.cast(),
                    options_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            // SAFETY: caller supplies accepted immutable document range.
            let id = unsafe { submit_bytes(&p, &descriptor, data, len, &options) }?;
            // SAFETY: validated/reset caller slot.
            unsafe { out.write(std::ptr::without_provenance_mut(id)) };
            Ok(())
        })
    })
}
#[cfg(feature = "runtime")]
unsafe fn submit_bytes(
    p: &Printer,
    descriptor: &input::Input,
    data: *const u8,
    len: usize,
    options: &input::Input,
) -> Result<usize, Error> {
    let params = crate::submission::Params::parse(descriptor, options, None, &p.manager.bytes)?;
    let slot = handles().reserve(Kind::Job, Some(p.owner))?;
    // SAFETY: caller supplies immutable readable accepted document bytes.
    if params.is_structured() && len != 0 {
        return Err(invalid());
    }
    let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
    let id = params
        .owned(data)
        .submit(&p.manager.engine.printer(&p.id)?)?;
    let id = slot.publish(Arc::new(Job {
        manager: p.manager.clone(),
        id,
    }))?;
    Ok(id)
}
/// Submit bytes with title/origin/hold/retention/renderTime metadata.
/// # Safety
/// Out is aligned writable storage. Text arguments supply their specified UTF8
/// lengths, or remain readable through first NUL within1048577bytes in the
/// convenience form. Data supplies len immutable bytes (null only at zero len).
/// Inputs are disjoint from out until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_submit_with_sync_n(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    descriptor_len: usize,
    data: *const u8,
    len: usize,
    options: *const c_char,
    options_len: usize,
    metadata: *const c_char,
    metadata_len: usize,
    out: *mut *mut ReyinJob,
) -> i32 {
    status::boundary(|| {
        // SAFETY: forwarded caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor = unsafe {
                input::copy_text(
                    descriptor.cast(),
                    descriptor_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options = unsafe {
                input::copy_text(
                    options.cast(),
                    options_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            // SAFETY: caller supplies accepted immutable metadata storage.
            let metadata = unsafe {
                input::copy_text(
                    metadata.cast(),
                    metadata_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            let params = crate::submission::Params::parse(
                &descriptor,
                &options,
                Some(&metadata),
                &p.manager.bytes,
            )?;
            let slot = handles().reserve(Kind::Job, Some(p.owner))?;
            // SAFETY: caller supplies accepted immutable document range.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let id = params
                .owned(data)
                .submit(&p.manager.engine.printer(&p.id)?)?;
            let id = slot.publish(Arc::new(Job {
                manager: p.manager.clone(),
                id,
            }))?;
            // SAFETY: validated/reset caller output slot.
            unsafe { out.write(std::ptr::without_provenance_mut(id)) };
            Ok(())
        })
    })
}
/// Submit bytes with title/origin/hold/retention/renderTime metadata.
/// # Safety
/// Out is aligned writable storage. Text arguments supply their specified UTF8
/// lengths, or remain readable through first NUL within1048577bytes in the
/// convenience form. Data supplies len immutable bytes (null only at zero len).
/// Inputs are disjoint from out until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_submit_with_sync(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    data: *const u8,
    len: usize,
    options: *const c_char,
    metadata: *const c_char,
    out: *mut *mut ReyinJob,
) -> i32 {
    status::boundary(|| {
        // SAFETY: forwarded caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor =
                unsafe { input::copy_c_text(descriptor.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options =
                unsafe { input::copy_c_text(options.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            // SAFETY: caller supplies accepted immutable metadata storage.
            let metadata =
                unsafe { input::copy_c_text(metadata.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            let params = crate::submission::Params::parse(
                &descriptor,
                &options,
                Some(&metadata),
                &p.manager.bytes,
            )?;
            let slot = handles().reserve(Kind::Job, Some(p.owner))?;
            // SAFETY: caller supplies accepted immutable document range.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let id = params
                .owned(data)
                .submit(&p.manager.engine.printer(&p.id)?)?;
            let id = slot.publish(Arc::new(Job {
                manager: p.manager.clone(),
                id,
            }))?;
            // SAFETY: validated/reset caller output slot.
            unsafe { out.write(std::ptr::without_provenance_mut(id)) };
            Ok(())
        })
    })
}
/// Submit asynchronously; success callback JSON contains jobId (no owned handle).
/// # Safety
/// Text supplies specified UTF8 lengths or readable storage through first NUL
/// within1048577bytes in convenience forms; data supplies len readable immutable
/// bytes (null only at zero len). All inputs are copied before return. Callback
/// returns promptly without unwinding; userdata permits worker access through
/// completion or manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_submit_n(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    descriptor_len: usize,
    data: *const u8,
    len: usize,
    options: *const c_char,
    options_len: usize,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            if callback.is_none() {
                return Err(invalid());
            }
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor = unsafe {
                input::copy_text(
                    descriptor.cast(),
                    descriptor_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options = unsafe {
                input::copy_text(
                    options.cast(),
                    options_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            let params =
                crate::submission::Params::parse(&descriptor, &options, None, &p.manager.bytes)?;
            // SAFETY: caller supplies immutable readable accepted document bytes.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let prepared = params.owned(data);
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let id = prepared.submit(&p.manager.engine.printer(&p.id)?)?;
                    #[derive(serde::Serialize)]
                    #[serde(rename_all = "camelCase")]
                    struct Submitted {
                        job_id: reyin::JobId,
                    }
                    out.write(&Submitted { job_id: id })
                },
            )
        })
    })
}
/// Submit asynchronously; success callback JSON contains jobId (no owned handle).
/// # Safety
/// Text supplies specified UTF8 lengths or readable storage through first NUL
/// within1048577bytes in convenience forms; data supplies len readable immutable
/// bytes (null only at zero len). All inputs are copied before return. Callback
/// returns promptly without unwinding; userdata permits worker access through
/// completion or manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_submit(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    data: *const u8,
    len: usize,
    options: *const c_char,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            if callback.is_none() {
                return Err(invalid());
            }
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor =
                unsafe { input::copy_c_text(descriptor.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options =
                unsafe { input::copy_c_text(options.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            let params =
                crate::submission::Params::parse(&descriptor, &options, None, &p.manager.bytes)?;
            // SAFETY: caller supplies immutable readable accepted document bytes.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let prepared = params.owned(data);
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let id = prepared.submit(&p.manager.engine.printer(&p.id)?)?;
                    #[derive(serde::Serialize)]
                    #[serde(rename_all = "camelCase")]
                    struct Submitted {
                        job_id: reyin::JobId,
                    }
                    out.write(&Submitted { job_id: id })
                },
            )
        })
    })
}
/// Submit asynchronously; success callback JSON contains jobId (no owned handle).
/// # Safety
/// Text supplies specified UTF8 lengths or readable storage through first NUL
/// within1048577bytes in convenience forms; data supplies len readable immutable
/// bytes (null only at zero len). All inputs are copied before return. Callback
/// returns promptly without unwinding; userdata permits worker access through
/// completion or manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_submit_with_n(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    descriptor_len: usize,
    data: *const u8,
    len: usize,
    options: *const c_char,
    options_len: usize,
    metadata: *const c_char,
    metadata_len: usize,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            if callback.is_none() {
                return Err(invalid());
            }
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor = unsafe {
                input::copy_text(
                    descriptor.cast(),
                    descriptor_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options = unsafe {
                input::copy_text(
                    options.cast(),
                    options_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            // SAFETY: caller supplies accepted immutable metadata storage.
            let metadata = unsafe {
                input::copy_text(
                    metadata.cast(),
                    metadata_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            let params = crate::submission::Params::parse(
                &descriptor,
                &options,
                Some(&metadata),
                &p.manager.bytes,
            )?;
            // SAFETY: caller supplies immutable readable accepted document bytes.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let prepared = params.owned(data);
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let id = prepared.submit(&p.manager.engine.printer(&p.id)?)?;
                    #[derive(serde::Serialize)]
                    #[serde(rename_all = "camelCase")]
                    struct Submitted {
                        job_id: reyin::JobId,
                    }
                    out.write(&Submitted { job_id: id })
                },
            )
        })
    })
}
/// Submit asynchronously; success callback JSON contains jobId (no owned handle).
/// # Safety
/// Text supplies specified UTF8 lengths or readable storage through first NUL
/// within1048577bytes in convenience forms; data supplies len readable immutable
/// bytes (null only at zero len). All inputs are copied before return. Callback
/// returns promptly without unwinding; userdata permits worker access through
/// completion or manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_submit_with(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    data: *const u8,
    len: usize,
    options: *const c_char,
    metadata: *const c_char,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            if callback.is_none() {
                return Err(invalid());
            }
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor =
                unsafe { input::copy_c_text(descriptor.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options =
                unsafe { input::copy_c_text(options.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            // SAFETY: caller supplies accepted immutable metadata storage.
            let metadata =
                unsafe { input::copy_c_text(metadata.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            let params = crate::submission::Params::parse(
                &descriptor,
                &options,
                Some(&metadata),
                &p.manager.bytes,
            )?;
            // SAFETY: caller supplies immutable readable accepted document bytes.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let prepared = params.owned(data);
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let id = prepared.submit(&p.manager.engine.printer(&p.id)?)?;
                    #[derive(serde::Serialize)]
                    #[serde(rename_all = "camelCase")]
                    struct Submitted {
                        job_id: reyin::JobId,
                    }
                    out.write(&Submitted { job_id: id })
                },
            )
        })
    })
}
/// Submit and wait for a terminal job snapshot, synchronously or by callback.
/// # Safety
/// Text supplies specified immutable UTF8 lengths, or readable storage through
/// first NUL within1048577bytes in convenience forms; data supplies len readable
/// immutable bytes (null only at zero len). Sync out is aligned writable storage,
/// disjoint from inputs. Async callback returns promptly without unwinding;
/// userdata permits worker access until completion/manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_print_sync_n(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    descriptor_len: usize,
    data: *const u8,
    len: usize,
    options: *const c_char,
    options_len: usize,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller supplies aligned writable output storage.
        unsafe { reset(out) }?;
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor = unsafe {
                input::copy_text(
                    descriptor.cast(),
                    descriptor_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options = unsafe {
                input::copy_text(
                    options.cast(),
                    options_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            let params =
                crate::submission::Params::parse(&descriptor, &options, None, &p.manager.bytes)?;
            let mut response = api::strings().prepare(&p.manager.bytes)?;
            // SAFETY: caller supplies accepted immutable document range.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let id = params
                .owned(data)
                .submit(&p.manager.engine.printer(&p.id)?)?;
            let info = p.manager.engine.job_wait(&id)?;
            response.write(&wire::JobView(&info))?;
            let pointer = response.publish()?;
            // SAFETY: validated/reset caller output storage.
            unsafe { out.write(pointer) };
            Ok(())
        })
    })
}
/// Submit and wait for a terminal job snapshot, synchronously or by callback.
/// # Safety
/// Text supplies specified immutable UTF8 lengths, or readable storage through
/// first NUL within1048577bytes in convenience forms; data supplies len readable
/// immutable bytes (null only at zero len). Sync out is aligned writable storage,
/// disjoint from inputs. Async callback returns promptly without unwinding;
/// userdata permits worker access until completion/manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_print_n(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    descriptor_len: usize,
    data: *const u8,
    len: usize,
    options: *const c_char,
    options_len: usize,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        if callback.is_none() {
            return Err(invalid());
        }
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor = unsafe {
                input::copy_text(
                    descriptor.cast(),
                    descriptor_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options = unsafe {
                input::copy_text(
                    options.cast(),
                    options_len,
                    wire::MAX_JSON,
                    &p.manager.bytes,
                )
            }?;
            let params =
                crate::submission::Params::parse(&descriptor, &options, None, &p.manager.bytes)?;

            // SAFETY: caller supplies accepted immutable document range.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let prepared = params.owned(data);
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let id = prepared.submit(&p.manager.engine.printer(&p.id)?)?;
                    let info = p.manager.engine.job_wait(&id)?;
                    out.write(&wire::JobView(&info))
                },
            )
        })
    })
}
/// Submit and wait for a terminal job snapshot, synchronously or by callback.
/// # Safety
/// Text supplies specified immutable UTF8 lengths, or readable storage through
/// first NUL within1048577bytes in convenience forms; data supplies len readable
/// immutable bytes (null only at zero len). Sync out is aligned writable storage,
/// disjoint from inputs. Async callback returns promptly without unwinding;
/// userdata permits worker access until completion/manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_print_sync(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    data: *const u8,
    len: usize,
    options: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller supplies aligned writable output storage.
        unsafe { reset(out) }?;
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor =
                unsafe { input::copy_c_text(descriptor.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options =
                unsafe { input::copy_c_text(options.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            let params =
                crate::submission::Params::parse(&descriptor, &options, None, &p.manager.bytes)?;
            let mut response = api::strings().prepare(&p.manager.bytes)?;
            // SAFETY: caller supplies accepted immutable document range.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let id = params
                .owned(data)
                .submit(&p.manager.engine.printer(&p.id)?)?;
            let info = p.manager.engine.job_wait(&id)?;
            response.write(&wire::JobView(&info))?;
            let pointer = response.publish()?;
            // SAFETY: validated/reset caller output storage.
            unsafe { out.write(pointer) };
            Ok(())
        })
    })
}
/// Submit and wait for a terminal job snapshot, synchronously or by callback.
/// # Safety
/// Text supplies specified immutable UTF8 lengths, or readable storage through
/// first NUL within1048577bytes in convenience forms; data supplies len readable
/// immutable bytes (null only at zero len). Sync out is aligned writable storage,
/// disjoint from inputs. Async callback returns promptly without unwinding;
/// userdata permits worker access until completion/manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_print(
    token: *mut ReyinPrinter,
    descriptor: *const c_char,
    data: *const u8,
    len: usize,
    options: *const c_char,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        if callback.is_none() {
            return Err(invalid());
        }
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable descriptor storage.
            let descriptor =
                unsafe { input::copy_c_text(descriptor.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            // SAFETY: caller supplies accepted immutable options storage.
            let options =
                unsafe { input::copy_c_text(options.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            let params =
                crate::submission::Params::parse(&descriptor, &options, None, &p.manager.bytes)?;

            // SAFETY: caller supplies accepted immutable document range.
            if params.is_structured() && len != 0 {
                return Err(invalid());
            }
            let data = unsafe { input::copy_bytes(data, len, 64 * 1024 * 1024, &p.manager.bytes) }?;
            let prepared = params.owned(data);
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let id = prepared.submit(&p.manager.engine.printer(&p.id)?)?;
                    let info = p.manager.engine.job_wait(&id)?;
                    out.write(&wire::JobView(&info))
                },
            )
        })
    })
}
/// Calibrate and return {"measuredLength":<micrometres|null>} as owned JSON.
/// # Safety
/// Out is aligned writable storage; free returned JSON with reyin_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_calibrate_sync(
    token: *mut ReyinPrinter,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let p = printer(token)?;
            let mut response = api::strings().prepare(&p.manager.bytes)?;
            let length = p.manager.engine.printer(&p.id)?.calibrate()?;
            response.write(&Calibrated {
                measured_length: length,
            })?;
            let pointer = response.publish()?;
            // SAFETY: output was reset/validated.
            unsafe { out.write(pointer) };
            Ok(())
        })
    })
}
#[cfg(feature = "runtime")]
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Calibrated {
    measured_length: Option<reyin::Um>,
}
/// Calibrate asynchronously; callback shape matches the synchronous result.
/// # Safety
/// Callback returns promptly without unwinding; userdata permits worker access
/// until completion or successful external manager free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_calibrate(
    token: *mut ReyinPrinter,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let length = p.manager.engine.printer(&p.id)?.calibrate()?;
                    out.write(&Calibrated {
                        measured_length: length,
                    })
                },
            )
        })
    })
}
/// Wait for a terminal job snapshot, returned as owned JSON.
/// # Safety
/// Out must be aligned writable storage; free its result with reyin_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_wait_sync(token: *mut ReyinJob, out: *mut *mut c_char) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let j = job(token)?;
            let state = j.manager.engine.job_wait(&j.id)?;
            // SAFETY: output storage validated/reset.
            unsafe { emit(&wire::JobView(&state), &j.manager.bytes, out) }
        })
    })
}
/// Return a nonblocking job snapshot as owned JSON.
/// # Safety
/// Out must be aligned writable storage; free its result with reyin_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_info_json(token: *mut ReyinJob, out: *mut *mut c_char) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let j = job(token)?;
            let state = j.manager.engine.job_info(&j.id)?;
            // SAFETY: output storage validated/reset.
            unsafe { emit(&wire::JobView(&state), &j.manager.bytes, out) }
        })
    })
}
/// Query at most256jobs using a filter object with required limit1..256,
/// optional printer/before IDs and up to16states. Returns an owned JSON array.
/// # Safety
/// Out is aligned writable storage. Filter is readable immutable UTF8 storage
/// for the specified length (or through its first NUL within1048577bytes in
/// the convenience form), disjoint from out until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_jobs_sync_n(
    token: *mut ReyinManager,
    filter: *const c_char,
    len: usize,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies accepted immutable filter storage.
            let input =
                unsafe { input::copy_text(filter.cast(), len, wire::MAX_JSON, &state.bytes) }?;
            let filter = wire::parse_fixed::<crate::query::Filter>(&input, &state.bytes)?;
            filter.value.validate()?;
            let jobs = state.engine.jobs(filter.value.core())?;
            // SAFETY: validated/reset caller output storage.
            unsafe { emit(&wire::Jobs(&jobs), &state.bytes, out) }
        })
    })
}
/// Query at most256jobs using a filter object with required limit1..256,
/// optional printer/before IDs and up to16states. Returns an owned JSON array.
/// # Safety
/// Out is aligned writable storage. Filter is readable immutable UTF8 storage
/// for the specified length (or through its first NUL within1048577bytes in
/// the convenience form), disjoint from out until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_jobs_sync(
    token: *mut ReyinManager,
    filter: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    status::boundary(|| {
        // SAFETY: caller output contract.
        unsafe { reset(out) }?;
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies accepted immutable filter storage.
            let input = unsafe { input::copy_c_text(filter.cast(), wire::MAX_JSON, &state.bytes) }?;
            let filter = wire::parse_fixed::<crate::query::Filter>(&input, &state.bytes)?;
            filter.value.validate()?;
            let jobs = state.engine.jobs(filter.value.core())?;
            // SAFETY: validated/reset caller output storage.
            unsafe { emit(&wire::Jobs(&jobs), &state.bytes, out) }
        })
    })
}
/// Query jobs asynchronously with the same bounded filter as the sync form.
/// # Safety
/// Filter supplies readable immutable UTF8 bytes for its specified length, or
/// through first NUL within1048577bytes for the convenience form. Inputs are
/// copied before return. Callback must not unwind and must return promptly;
/// userdata permits worker-thread access through completion/manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_jobs_n(
    token: *mut ReyinManager,
    filter: *const c_char,
    len: usize,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies accepted immutable filter storage.
            let input =
                unsafe { input::copy_text(filter.cast(), len, wire::MAX_JSON, &state.bytes) }?;
            let filter = wire::parse_fixed::<crate::query::Filter>(&input, &state.bytes)?;
            filter.value.validate()?;
            let owned = state.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    // Move the entire parsed DTO so its reservation survives the query.
                    let filter = filter;
                    let jobs = owned.engine.jobs(filter.value.core())?;
                    out.write(&wire::Jobs(&jobs))
                },
            )
        })
    })
}
/// Query jobs asynchronously with the same bounded filter as the sync form.
/// # Safety
/// Filter supplies readable immutable UTF8 bytes for its specified length, or
/// through first NUL within1048577bytes for the convenience form. Inputs are
/// copied before return. Callback must not unwind and must return promptly;
/// userdata permits worker-thread access through completion/manager quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_jobs(
    token: *mut ReyinManager,
    filter: *const c_char,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies accepted immutable filter storage.
            let input = unsafe { input::copy_c_text(filter.cast(), wire::MAX_JSON, &state.bytes) }?;
            let filter = wire::parse_fixed::<crate::query::Filter>(&input, &state.bytes)?;
            filter.value.validate()?;
            let owned = state.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    // Move the entire parsed DTO so its reservation survives the query.
                    let filter = filter;
                    let jobs = owned.engine.jobs(filter.value.core())?;
                    out.write(&wire::Jobs(&jobs))
                },
            )
        })
    })
}
/// Resolve a durable job ID without waiting for it to become terminal.
/// # Safety
/// Out is aligned writable storage. ID supplies len immutable UTF8 bytes,
/// disjoint from out for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_job_n(
    token: *mut ReyinManager,
    id: *const c_char,
    len: usize,
    out: *mut *mut ReyinJob,
) -> i32 {
    status::boundary(|| {
        // SAFETY: forwarded writable output contract.
        unsafe { reset(out) }?;
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies the readable immutable ID range.
            let input = unsafe { input::copy_text(id.cast(), len, 4096, &state.bytes) }?;
            lookup_job(token.addr(), state, &input, out)
        })
    })
}
/// Resolve a NUL-terminated durable job ID without waiting.
/// # Safety
/// Out is aligned writable storage. ID is readable/immutable through its first
/// NUL or4097bytes, disjoint from out until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_job(
    token: *mut ReyinManager,
    id: *const c_char,
    out: *mut *mut ReyinJob,
) -> i32 {
    status::boundary(|| {
        // SAFETY: forwarded writable output contract.
        unsafe { reset(out) }?;
        runtime!({
            let state = manager(token)?;
            // SAFETY: caller supplies bounded readable immutable ID storage.
            let input = unsafe { input::copy_c_text(id.cast(), 4096, &state.bytes) }?;
            lookup_job(token.addr(), state, &input, out)
        })
    })
}
#[cfg(feature = "runtime")]
fn lookup_job(
    owner: usize,
    state: Arc<crate::runtime::Manager>,
    input: &input::Input,
    out: *mut *mut ReyinJob,
) -> Result<(), Error> {
    use serde::Deserialize;
    let id = reyin::JobId::deserialize(
        serde::de::value::StrDeserializer::<serde_json::Error>::new(input.text()?),
    )
    .map_err(|_| invalid())?;
    let slot = handles().reserve(Kind::Job, Some(owner))?;
    state.engine.job_info(&id)?;
    let id = slot.publish(Arc::new(Job { manager: state, id }))?;
    // SAFETY: only called by exports after validating/resetting caller storage.
    unsafe { out.write(std::ptr::without_provenance_mut(id)) };
    Ok(())
}
#[cfg(feature = "runtime")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Resume {
    from: ResumeKind,
    label: Option<u32>,
}
#[cfg(feature = "runtime")]
#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ResumeKind {
    FirstUnconfirmed,
    Label,
    Skip,
}
#[cfg(feature = "runtime")]
impl wire::FixedInput for Resume {}
#[cfg(feature = "runtime")]
fn resume_from(input: &input::Input, budget: &Budget) -> Result<reyin::ResumeFrom, Error> {
    let request = wire::parse_fixed::<Resume>(input, budget)?;
    let from = match (request.value.from, request.value.label) {
        (ResumeKind::FirstUnconfirmed, None) => reyin::ResumeFrom::FirstUnconfirmed,
        (ResumeKind::Skip, None) => reyin::ResumeFrom::Skip,
        (ResumeKind::Label, Some(label @ 1..)) => reyin::ResumeFrom::Label(label),
        _ => return Err(invalid()),
    };
    Ok(from)
}
#[cfg(feature = "runtime")]
fn resume_job(j: &Job, input: &input::Input) -> Result<(), Error> {
    j.manager
        .engine
        .job_resume(&j.id, resume_from(input, &j.manager.bytes)?)
}
/// Resume a paused job using {"from":"first-unconfirmed"}, {"from":"skip"},
/// or `{"from":"label","label":<one-based index>}`.
/// # Safety
/// Request supplies len readable immutable UTF8 bytes until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_resume_sync_n(
    token: *mut ReyinJob,
    request: *const c_char,
    len: usize,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            // SAFETY: caller supplies accepted immutable request range.
            let input =
                unsafe { input::copy_text(request.cast(), len, wire::MAX_JSON, &j.manager.bytes) }?;
            resume_job(&j, &input)
        })
    })
}
/// NUL-terminated resume request; same JSON shapes as the length form.
/// # Safety
/// Request remains readable/immutable through its first NUL or1048577bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_resume_sync(
    token: *mut ReyinJob,
    request: *const c_char,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            // SAFETY: caller supplies bounded readable immutable C string.
            let input =
                unsafe { input::copy_c_text(request.cast(), wire::MAX_JSON, &j.manager.bytes) }?;
            resume_job(&j, &input)
        })
    })
}
/// Apply printer settings using a length-delimited model PrintOptions object.
/// # Safety
/// Options supplies len readable immutable UTF8 bytes until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_apply_settings_sync_n(
    token: *mut ReyinPrinter,
    options: *const c_char,
    len: usize,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable options range.
            let input =
                unsafe { input::copy_text(options.cast(), len, wire::MAX_JSON, &p.manager.bytes) }?;
            let options = wire::parse_fixed::<reyin::PrintOptions>(&input, &p.manager.bytes)?;
            p.manager
                .engine
                .printer(&p.id)?
                .apply_settings(&options.value)
        })
    })
}
/// Apply printer settings using a NUL-terminated model PrintOptions object.
/// # Safety
/// Options remains readable/immutable through its first NUL or1048577bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_apply_settings_sync(
    token: *mut ReyinPrinter,
    options: *const c_char,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies bounded readable immutable C string.
            let input =
                unsafe { input::copy_c_text(options.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            let options = wire::parse_fixed::<reyin::PrintOptions>(&input, &p.manager.bytes)?;
            p.manager
                .engine
                .printer(&p.id)?
                .apply_settings(&options.value)
        })
    })
}
/// Request the driver's identify action; unsupported drivers return12.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_printer_identify_sync(token: *mut ReyinPrinter) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            p.manager.engine.printer(&p.id)?.identify()
        })
    })
}
/// Cancel one job. Unknown/stale/cross-kind tokens return14.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_job_cancel_sync(token: *mut ReyinJob) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            j.manager.engine.job_cancel(&j.id)
        })
    })
}
/// Hold one job, preserving core's typed state validation.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_job_hold_sync(token: *mut ReyinJob) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            j.manager.engine.job_hold(&j.id)
        })
    })
}
/// Release one held job.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_job_release_sync(token: *mut ReyinJob) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            j.manager.engine.job_release(&j.id)
        })
    })
}
/// Resume a paused job asynchronously on the mutation lane.
/// # Safety
/// Request is immutable/readable for its specified UTF8 length, or through first
/// NUL within1048577bytes in the convenience form. Callback returns promptly
/// without unwinding; userdata permits worker access through completion/quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_resume_n(
    token: *mut ReyinJob,
    request: *const c_char,
    len: usize,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            // SAFETY: caller supplies accepted immutable request storage.
            let input =
                unsafe { input::copy_text(request.cast(), len, wire::MAX_JSON, &j.manager.bytes) }?;
            let from = resume_from(&input, &j.manager.bytes)?;
            let state = j.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Mutation,
                callback,
                user,
                move |out| {
                    j.manager.engine.job_resume(&j.id, from)?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}
/// Resume a paused job asynchronously on the mutation lane.
/// # Safety
/// Request is immutable/readable for its specified UTF8 length, or through first
/// NUL within1048577bytes in the convenience form. Callback returns promptly
/// without unwinding; userdata permits worker access through completion/quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_resume(
    token: *mut ReyinJob,
    request: *const c_char,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            // SAFETY: caller supplies accepted immutable request storage.
            let input =
                unsafe { input::copy_c_text(request.cast(), wire::MAX_JSON, &j.manager.bytes) }?;
            let from = resume_from(&input, &j.manager.bytes)?;
            let state = j.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Mutation,
                callback,
                user,
                move |out| {
                    j.manager.engine.job_resume(&j.id, from)?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}
/// Apply model PrintOptions asynchronously; inputs are copied before admission.
/// # Safety
/// Options is immutable/readable for its specified UTF8 length, or through first
/// NUL within1048577bytes in the convenience form. Callback returns promptly
/// without unwinding; userdata permits worker access through completion/quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_apply_settings_n(
    token: *mut ReyinPrinter,
    options: *const c_char,
    len: usize,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable options storage.
            let input =
                unsafe { input::copy_text(options.cast(), len, wire::MAX_JSON, &p.manager.bytes) }?;
            let options = wire::parse_fixed::<reyin::PrintOptions>(&input, &p.manager.bytes)?;
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let options = options;
                    p.manager
                        .engine
                        .printer(&p.id)?
                        .apply_settings(&options.value)?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}
/// Apply model PrintOptions asynchronously; inputs are copied before admission.
/// # Safety
/// Options is immutable/readable for its specified UTF8 length, or through first
/// NUL within1048577bytes in the convenience form. Callback returns promptly
/// without unwinding; userdata permits worker access through completion/quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_apply_settings(
    token: *mut ReyinPrinter,
    options: *const c_char,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable options storage.
            let input =
                unsafe { input::copy_c_text(options.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            let options = wire::parse_fixed::<reyin::PrintOptions>(&input, &p.manager.bytes)?;
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let options = options;
                    p.manager
                        .engine
                        .printer(&p.id)?
                        .apply_settings(&options.value)?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}
/// Request identify asynchronously; unsupported drivers report12 in callback.
/// # Safety
/// Callback returns promptly without unwinding; userdata permits worker access
/// through completion or successful external manager free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_identify(
    token: *mut ReyinPrinter,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    p.manager.engine.printer(&p.id)?.identify()?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}
#[cfg(feature = "runtime")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaRequest {
    roll: reyin::Roll,
    media: reyin::media::MediaProfile,
}
#[cfg(feature = "runtime")]
impl wire::FixedInput for MediaRequest {}
#[cfg(feature = "runtime")]
fn validate_media(request: &MediaRequest) -> Result<(), Error> {
    let media = &request.media;
    let valid = |text: &str| text.len() <= 4096 && !text.contains('\0');
    if media.schema_version != 1
        || media.id.0.is_empty()
        || !valid(&media.id.0)
        || !valid(&media.name)
        || media
            .pinned_printer
            .as_ref()
            .is_some_and(|id| !valid(&id.0))
        || media.vendor_code.as_ref().is_some_and(|code| !valid(code))
        || !media.validate().is_empty()
    {
        return Err(Error::new(
            ErrorCode::EInvalidDocument,
            "invalid FFI media profile",
        ));
    }
    Ok(())
}
/// Assign a media profile using `{"roll":<model Roll>,"media":<MediaProfile>}`.
/// # Safety
/// Request is immutable/readable for its specified UTF8 length, or through first
/// NUL within1048577bytes in the convenience form. Async callbacks return promptly
/// without unwinding; userdata permits worker access through completion/quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_set_media_sync_n(
    token: *mut ReyinPrinter,
    request: *const c_char,
    len: usize,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable request storage.
            let input =
                unsafe { input::copy_text(request.cast(), len, wire::MAX_JSON, &p.manager.bytes) }?;
            let request = wire::parse_fixed::<MediaRequest>(&input, &p.manager.bytes)?;
            validate_media(&request.value)?;
            p.manager
                .engine
                .printer(&p.id)?
                .set_media(request.value.roll, request.value.media)
        })
    })
}
/// Assign a media profile using `{"roll":<model Roll>,"media":<MediaProfile>}`.
/// # Safety
/// Request is immutable/readable for its specified UTF8 length, or through first
/// NUL within1048577bytes in the convenience form. Async callbacks return promptly
/// without unwinding; userdata permits worker access through completion/quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_set_media_n(
    token: *mut ReyinPrinter,
    request: *const c_char,
    len: usize,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable request storage.
            let input =
                unsafe { input::copy_text(request.cast(), len, wire::MAX_JSON, &p.manager.bytes) }?;
            let request = wire::parse_fixed::<MediaRequest>(&input, &p.manager.bytes)?;
            validate_media(&request.value)?;
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let request = request;
                    p.manager
                        .engine
                        .printer(&p.id)?
                        .set_media(request.value.roll, request.value.media)?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}
/// Assign a media profile using `{"roll":<model Roll>,"media":<MediaProfile>}`.
/// # Safety
/// Request is immutable/readable for its specified UTF8 length, or through first
/// NUL within1048577bytes in the convenience form. Async callbacks return promptly
/// without unwinding; userdata permits worker access through completion/quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_set_media_sync(
    token: *mut ReyinPrinter,
    request: *const c_char,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable request storage.
            let input =
                unsafe { input::copy_c_text(request.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            let request = wire::parse_fixed::<MediaRequest>(&input, &p.manager.bytes)?;
            validate_media(&request.value)?;
            p.manager
                .engine
                .printer(&p.id)?
                .set_media(request.value.roll, request.value.media)
        })
    })
}
/// Assign a media profile using `{"roll":<model Roll>,"media":<MediaProfile>}`.
/// # Safety
/// Request is immutable/readable for its specified UTF8 length, or through first
/// NUL within1048577bytes in the convenience form. Async callbacks return promptly
/// without unwinding; userdata permits worker access through completion/quiescence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_set_media(
    token: *mut ReyinPrinter,
    request: *const c_char,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            // SAFETY: caller supplies accepted immutable request storage.
            let input =
                unsafe { input::copy_c_text(request.cast(), wire::MAX_JSON, &p.manager.bytes) }?;
            let request = wire::parse_fixed::<MediaRequest>(&input, &p.manager.bytes)?;
            validate_media(&request.value)?;
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let request = request;
                    p.manager
                        .engine
                        .printer(&p.id)?
                        .set_media(request.value.roll, request.value.media)?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}
/// Release a job token. This does not cancel a durable job.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_job_free(token: *mut ReyinJob) -> i32 {
    status::boundary(|| {
        runtime!({
            handles().remove::<Job>(token.addr(), Kind::Job)?;
            Ok(())
        })
    })
}

/// Discover asynchronously. On admission success exactly one callback runs.
/// # Safety
/// Callback must return promptly without unwinding. Userdata remains valid and
/// permits worker-thread access until callback return or successful manager free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_manager_discover(
    token: *mut ReyinManager,
    timeout_ms: u32,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            if timeout_ms > 30000 {
                return Err(invalid());
            }
            let state = manager(token)?;
            let owned = state.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let printers = owned
                        .engine
                        .discover(Duration::from_millis(u64::from(timeout_ms)))?;
                    if printers.len() > 256 {
                        return Err(Error::new(
                            ErrorCode::EDocumentTooLarge,
                            "FFI discovery result exceeds limit",
                        ));
                    }
                    out.write(&wire::Printers(&printers))
                },
            )
        })
    })
}
/// Query status asynchronously on the urgent lane.
/// # Safety
/// Callback must return promptly without unwinding; userdata remains valid for
/// worker-thread access until callback return or successful manager free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_printer_status(
    token: *mut ReyinPrinter,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let p = printer(token)?;
            let state = p.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Urgent,
                callback,
                user,
                move |out| out.write(&p.manager.engine.printer(&p.id)?.status()?),
            )
        })
    })
}
/// Wait a job asynchronously on the ordinary lane.
/// # Safety
/// Callback must return promptly without unwinding; userdata remains valid for
/// worker-thread access until callback return or successful manager free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_wait(
    token: *mut ReyinJob,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            let state = j.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Ordinary,
                callback,
                user,
                move |out| {
                    let info = j.manager.engine.job_wait(&j.id)?;
                    out.write(&wire::JobView(&info))
                },
            )
        })
    })
}
/// Cancel a job asynchronously on the urgent lane.
/// # Safety
/// Callback must return promptly without unwinding; userdata remains valid for
/// worker-thread access until callback return or successful manager free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_cancel(
    token: *mut ReyinJob,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            let state = j.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Urgent,
                callback,
                user,
                move |out| {
                    j.manager.engine.job_cancel(&j.id)?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}
/// Hold a job asynchronously on the urgent lane.
/// # Safety
/// Callback must return promptly without unwinding; userdata remains valid for
/// worker-thread access until callback return or successful manager free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_hold(
    token: *mut ReyinJob,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            let state = j.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Urgent,
                callback,
                user,
                move |out| {
                    j.manager.engine.job_hold(&j.id)?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}
/// Release a job asynchronously on the mutation lane.
/// # Safety
/// Callback must return promptly without unwinding; userdata remains valid for
/// worker-thread access until callback return or successful manager free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_job_release(
    token: *mut ReyinJob,
    callback: ReyinCallback,
    user: *mut std::ffi::c_void,
) -> i32 {
    status::boundary(|| {
        runtime!({
            let j = job(token)?;
            let state = j.manager.clone();
            crate::completion::enqueue(
                &state,
                crate::executor::Lane::Mutation,
                callback,
                user,
                move |out| {
                    j.manager.engine.job_release(&j.id)?;
                    out.write(&serde_json::json!({}))
                },
            )
        })
    })
}

#[cfg(all(test, feature = "runtime", feature = "sim"))]
#[allow(unsafe_code, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::ABI_TEST_LOCK as ABI_HANDLES_TEST;
    unsafe extern "C" fn collect_completion(
        user: *mut std::ffi::c_void,
        number: i32,
        json: *const c_char,
    ) {
        // SAFETY: test retains boxed sender through successful external free.
        let sender = unsafe { &*user.cast::<std::sync::mpsc::Sender<(i32, serde_json::Value)>>() };
        // SAFETY: completion retains borrowed JSON until callback returns.
        let value = serde_json::from_slice(unsafe { std::ffi::CStr::from_ptr(json) }.to_bytes())
            .unwrap_or(serde_json::Value::Null);
        let _ = sender.send((number, value));
    }
    #[derive(Default)]
    struct TestGate {
        open: std::sync::Mutex<bool>,
        changed: std::sync::Condvar,
    }
    impl TestGate {
        fn wait(&self) {
            let mut open = self
                .open
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*open {
                open = self
                    .changed
                    .wait(open)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
        fn release(&self) {
            *self
                .open
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            self.changed.notify_all();
        }
    }
    struct CallbackFixture {
        token: *mut ReyinManager,
        sender: Box<std::sync::mpsc::Sender<(i32, serde_json::Value)>>,
        gate: Arc<TestGate>,
    }
    impl CallbackFixture {
        fn user(&mut self) -> *mut std::ffi::c_void {
            (&raw mut *self.sender).cast()
        }
    }
    impl Drop for CallbackFixture {
        fn drop(&mut self) {
            // Release blockers and join callbacks on assertion/timeout unwind too.
            // Field storage remains alive throughout this destructor.
            self.gate.release();
            let _ = reyin_manager_free(self.token);
        }
    }
    fn held_fixture(directory: &std::path::Path) -> (*mut ReyinManager, *mut ReyinJob) {
        let config = std::ffi::CString::new(
            serde_json::json!({"data_dir":directory,"mode":"simulator"}).to_string(),
        )
        .unwrap();
        let mut token = std::ptr::null_mut();
        // SAFETY: test owns immutable config and writable output storage.
        assert_eq!(unsafe { reyin_manager_new(config.as_ptr(), &mut token) }, 0);
        let state = manager(token).unwrap();
        let id = state
            .engine
            .discover(Duration::from_millis(100))
            .unwrap()
            .remove(0)
            .id;
        let options =
            serde_json::from_str(r#"{"mediaSize":{"width":20000,"length":10000}}"#).unwrap();
        // Fixture uses existing typed core submission to isolate callback lanes;
        // public submit-with coverage remains a separate package requirement.
        let id = state
            .engine
            .printer(&id)
            .unwrap()
            .submit_with(reyin::SubmitRequest {
                document: reyin::Document::Bytes {
                    format: reyin::DocumentFormat::Png,
                    data: reyin_fixtures::input("gradient_400x300.png")
                        .to_vec()
                        .into(),
                },
                options,
                title: "FFI held fixture".into(),
                origin: reyin::JobOrigin::Api,
                hold: true,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .unwrap();
        let id = handles()
            .insert(
                Kind::Job,
                Some(token.addr()),
                Arc::new(Job { manager: state, id }),
            )
            .unwrap();
        (token, std::ptr::without_provenance_mut(id))
    }
    #[test]
    fn saturated_ordinary_callbacks_cannot_block_release() {
        use crate::executor::Lane;
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let directory = tempfile::tempdir().unwrap();
        let (token, job) = held_fixture(directory.path());
        let (sender, receiver) = std::sync::mpsc::channel::<(i32, serde_json::Value)>();
        // Declare receiver before fixture so it also outlives unwind cleanup.
        let mut fixture = CallbackFixture {
            token,
            sender: Box::new(sender),
            gate: Arc::new(TestGate::default()),
        };
        let state = manager(token).unwrap();
        let (started, starts) = std::sync::mpsc::channel();
        for _ in 0..2 {
            let gate = fixture.gate.clone();
            let started = started.clone();
            state
                .dispatch(
                    Lane::Ordinary,
                    Box::new(move || {
                        let _ = started.send(());
                        gate.wait();
                    }),
                )
                .unwrap();
        }
        for _ in 0..2 {
            starts.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        let user = fixture.user();
        // SAFETY: boxed sender lives until manager free joins all callbacks.
        unsafe {
            for _ in 0..32 {
                assert_eq!(reyin_job_wait(job, Some(collect_completion), user), 0);
            }
            assert_eq!(reyin_job_wait(job, Some(collect_completion), user), 9);
            assert_eq!(reyin_job_release(job, Some(collect_completion), user), 0);
        }
        let (number, value) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(number, 0);
        assert_eq!(value, serde_json::json!({}));
        fixture.gate.release();
        for _ in 0..32 {
            let (number, info) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(number, 0);
            assert_eq!(info["labelsConfirmed"], 1);
        }
        assert_eq!(reyin_manager_free(token), 0);
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(fixture);
    }
    #[test]
    fn shutdown_drains_every_accepted_wait_callback() {
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let directory = tempfile::tempdir().unwrap();
        let (token, job) = held_fixture(directory.path());
        let (sender, receiver) = std::sync::mpsc::channel::<(i32, serde_json::Value)>();
        let mut fixture = CallbackFixture {
            token,
            sender: Box::new(sender),
            gate: Arc::new(TestGate::default()),
        };
        let user = fixture.user();
        // SAFETY: boxed sender retained until quiescent manager free returns.
        unsafe {
            for _ in 0..32 {
                assert_eq!(reyin_job_wait(job, Some(collect_completion), user), 0);
            }
        }
        assert_eq!(reyin_manager_free(token), 0);
        for _ in 0..32 {
            let (number, info) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_ne!(number, 0);
            assert!(info["code"].is_string());
        }
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(fixture);
    }
    #[test]
    fn callback_fixture_quiesces_during_injected_assertion_unwind() {
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let directory = tempfile::tempdir().unwrap();
        let (token, job) = held_fixture(directory.path());
        let (sender, receiver) = std::sync::mpsc::channel::<(i32, serde_json::Value)>();
        let reached_injection = std::cell::Cell::new(false);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut fixture = CallbackFixture {
                token,
                sender: Box::new(sender),
                gate: Arc::new(TestGate::default()),
            };
            let state = manager(token).unwrap();
            let (started, starts) = std::sync::mpsc::channel();
            for _ in 0..2 {
                let gate = fixture.gate.clone();
                let started = started.clone();
                state
                    .dispatch(
                        crate::executor::Lane::Ordinary,
                        Box::new(move || {
                            let _ = started.send(());
                            gate.wait();
                        }),
                    )
                    .unwrap();
            }
            for _ in 0..2 {
                starts.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            let user = fixture.user();
            // SAFETY: fixture retains sender through unwinding cleanup and joins.
            unsafe {
                for _ in 0..32 {
                    assert_eq!(reyin_job_wait(job, Some(collect_completion), user), 0);
                }
            }
            reached_injection.set(true);
            panic!("injected test assertion after callback admission");
        }));
        assert!(outcome.is_err());
        assert!(
            reached_injection.get(),
            "failed before the intended injection point"
        );
        for _ in 0..32 {
            assert_ne!(receiver.recv_timeout(Duration::from_secs(5)).unwrap().0, 0);
        }
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
        assert_eq!(reyin_manager_free(token), 14);
    }
    #[test]
    fn output_capacity_rejects_print_before_durable_submission() {
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct Session(*mut ReyinManager);
        impl Drop for Session {
            fn drop(&mut self) {
                let _ = reyin_manager_free(self.0);
            }
        }
        struct Outputs(Vec<*mut c_char>);
        impl Drop for Outputs {
            fn drop(&mut self) {
                for pointer in self.0.drain(..) {
                    let _ = api::strings().free(pointer);
                }
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let config = std::ffi::CString::new(
            serde_json::json!({"data_dir":directory.path(),"mode":"simulator"}).to_string(),
        )
        .unwrap();
        let mut token = std::ptr::null_mut();
        // SAFETY: test owns config and writable output storage.
        assert_eq!(unsafe { reyin_manager_new(config.as_ptr(), &mut token) }, 0);
        let _session = Session(token);
        let state = manager(token).unwrap();
        let id = state
            .engine
            .discover(Duration::from_millis(100))
            .unwrap()
            .remove(0)
            .id;
        let id = std::ffi::CString::new(id.0).unwrap();
        let mut printer = std::ptr::null_mut();
        // SAFETY: immutable ID and writable output slot.
        assert_eq!(
            unsafe { reyin_manager_printer(token, id.as_ptr(), &mut printer) },
            0
        );
        let mut outputs = Outputs(Vec::new());
        for _ in 0..4096 {
            outputs
                .0
                .push(api::strings().insert("{}", &state.bytes).unwrap());
        }
        let data = reyin_fixtures::input("gradient_400x300.png");
        let mut json = std::ptr::without_provenance_mut(123);
        // SAFETY: valid immutable fixture/literals and output storage.
        let first = unsafe {
            reyin_printer_print_sync(
                printer,
                cr#"{"format":"png"}"#.as_ptr(),
                data.as_ptr(),
                data.len(),
                cr#"{"mediaSize":{"width":20000,"length":10000}}"#.as_ptr(),
                &mut json,
            )
        };
        let rejected_null = json.is_null();
        let before = state
            .engine
            .jobs(reyin::JobFilter {
                limit: 256,
                ..Default::default()
            })
            .unwrap()
            .len();
        // Remove this pointer from ownership before freeing; address reuse must
        // not turn later fixture cleanup into a stale-pointer free.
        api::strings().free(outputs.0.pop().unwrap()).unwrap();
        // SAFETY: same valid fixture and output slot as above.
        let second = unsafe {
            reyin_printer_print_sync(
                printer,
                cr#"{"format":"png"}"#.as_ptr(),
                data.as_ptr(),
                data.len(),
                cr#"{"mediaSize":{"width":20000,"length":10000}}"#.as_ptr(),
                &mut json,
            )
        };
        let confirmed = if second == 0 {
            outputs.0.push(json);
            // SAFETY: successful export returned owned immutable C JSON.
            let info: serde_json::Value =
                serde_json::from_slice(unsafe { std::ffi::CStr::from_ptr(json) }.to_bytes())
                    .unwrap();
            info["labelsConfirmed"].as_u64()
        } else {
            None
        };
        let total = state
            .engine
            .jobs(reyin::JobFilter {
                limit: 256,
                ..Default::default()
            })
            .unwrap()
            .len();
        assert_eq!(first, 9);
        assert!(rejected_null);
        assert_eq!(before, 0);
        assert_eq!(second, 0);
        assert_eq!(confirmed, Some(1));
        assert_eq!(total, 1);
    }
    #[test]
    fn exported_sync_and_async_resume_finish_real_simulator_pauses() {
        use reyin::sim::{Emulator, Fault, SimDevice, SimProvider};
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let directory = tempfile::tempdir().unwrap();
        let device =
            SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "ffi-resume").with_faults(vec![
                Fault::PaperOutAfterLabels(1),
                Fault::PaperOutAfterLabels(3),
            ]);
        let provider = SimProvider::new();
        provider.add(device.clone());
        let mut builder = reyin::Manager::builder()
            .data_dir(directory.path())
            .transport(Arc::new(provider))
            .poll_intervals(Duration::from_millis(5), Duration::from_millis(5))
            .resume_policy(reyin::ResumePolicyDefaults {
                printer_fault: reyin::ResumePolicy::Ask,
                ..Default::default()
            });
        for driver in reyin::Drivers::all() {
            builder = builder.driver(driver);
        }
        let state = crate::runtime::Manager::from_builder(builder).unwrap();
        let owner = handles()
            .insert(Kind::Manager, None, state.clone())
            .unwrap();
        let token = std::ptr::without_provenance_mut(owner);
        let (sender, receiver) = std::sync::mpsc::channel::<(i32, serde_json::Value)>();
        let mut fixture = CallbackFixture {
            token,
            sender: Box::new(sender),
            gate: Arc::new(TestGate::default()),
        };
        let user = fixture.user();
        let id = state
            .engine
            .discover(Duration::from_millis(100))
            .unwrap()
            .remove(0)
            .id;
        let id = std::ffi::CString::new(id.0).unwrap();
        let mut printer = std::ptr::null_mut();
        // SAFETY: test owns immutable inputs, output slots and callback userdata
        // retained by fixture through every normal/unwinding manager cleanup.
        unsafe {
            assert_eq!(reyin_manager_printer(token, id.as_ptr(), &mut printer), 0);
            let data = reyin_fixtures::input("gradient_400x300.png");
            for asynchronous in [false, true] {
                let mut job_token = std::ptr::null_mut();
                assert_eq!(
                    reyin_printer_submit_sync(
                        printer,
                        cr#"{"format":"png"}"#.as_ptr(),
                        data.as_ptr(),
                        data.len(),
                        cr#"{"copies":2,"mediaSize":{"width":20000,"length":10000}}"#.as_ptr(),
                        &mut job_token
                    ),
                    0
                );
                let owned = job(job_token).unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                loop {
                    if owned.manager.engine.job_info(&owned.id).unwrap().state
                        == reyin::event::JobState::Paused
                    {
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "simulator did not pause"
                    );
                    std::thread::sleep(Duration::from_millis(2));
                }
                device.reload_media();
                let request = cr#"{"from":"first-unconfirmed"}"#;
                if asynchronous {
                    // Two ordinary waits must not prevent mutation-lane resume.
                    assert_eq!(reyin_job_wait(job_token, Some(collect_completion), user), 0);
                    assert_eq!(reyin_job_wait(job_token, Some(collect_completion), user), 0);
                    assert_eq!(
                        reyin_job_resume_n(
                            job_token,
                            request.as_ptr(),
                            request.to_bytes().len(),
                            Some(collect_completion),
                            user
                        ),
                        0
                    );
                    let mut complete = 0;
                    let mut resumed = 0;
                    for _ in 0..3 {
                        let (number, info) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
                        assert_eq!(number, 0);
                        if info.get("state").is_some() {
                            assert_eq!(info["labelsConfirmed"], 2);
                            complete += 1;
                        } else {
                            assert_eq!(info, serde_json::json!({}));
                            resumed += 1;
                        }
                    }
                    assert_eq!((complete, resumed), (2, 1));
                } else {
                    assert_eq!(
                        reyin_job_resume_sync_n(
                            job_token,
                            request.as_ptr(),
                            request.to_bytes().len()
                        ),
                        0
                    );
                    let mut json = std::ptr::null_mut();
                    assert_eq!(reyin_job_wait_sync(job_token, &mut json), 0);
                    let decoded = serde_json::from_slice::<serde_json::Value>(
                        std::ffi::CStr::from_ptr(json).to_bytes(),
                    );
                    assert_eq!(api::reyin_string_free(json), 0);
                    assert_eq!(decoded.unwrap()["labelsConfirmed"], 2);
                }
            }
        }
        assert_eq!(device.printed().len(), 4);
        assert_eq!(reyin_manager_free(token), 0);
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(fixture);
    }
    #[test]
    fn exported_free_rejects_callback_and_worker_reentry_before_invalidation() {
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let directory = tempfile::tempdir().unwrap();
        let config = std::ffi::CString::new(
            serde_json::json!({"data_dir":directory.path(),"mode":"simulator"}).to_string(),
        )
        .unwrap();
        let mut token = std::ptr::null_mut();
        // SAFETY: config CString and mutable output slot remain valid through call.
        assert_eq!(unsafe { reyin_manager_new(config.as_ptr(), &mut token) }, 0);
        assert_eq!(callback::invoke(|| reyin_manager_free(token)), 9);
        let state = manager(token).unwrap();
        state.ensure_open().unwrap();
        let id = token.addr();
        let (result, response) = std::sync::mpsc::channel();
        state
            .dispatch(
                crate::executor::Lane::Urgent,
                Box::new(move || {
                    result
                        .send(reyin_manager_free(std::ptr::without_provenance_mut(id)))
                        .unwrap();
                }),
            )
            .unwrap();
        assert_eq!(response.recv_timeout(Duration::from_secs(10)).unwrap(), 9);
        manager(token).unwrap().ensure_open().unwrap();
        drop(state);
        assert_eq!(reyin_manager_free(token), 0);
    }
    #[test]
    fn exhausted_handles_cannot_accept_a_print_before_returning_busy() {
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let directory = tempfile::tempdir().unwrap();
        let device = reyin::sim::SimDevice::new(
            reyin::sim::Emulator::Zpl,
            "zebra-zd421-203",
            "ffi-admission",
        );
        let provider = reyin::sim::SimProvider::new();
        provider.add(device.clone());
        let mut builder = reyin::Manager::builder()
            .data_dir(directory.path())
            .transport(Arc::new(provider));
        for driver in reyin::Drivers::all() {
            builder = builder.driver(driver);
        }
        let state = crate::runtime::Manager::from_builder(builder).unwrap();
        let id = handles()
            .insert(Kind::Manager, None, state.clone())
            .unwrap();
        let token = std::ptr::without_provenance_mut(id);
        let info = state
            .engine
            .discover(Duration::from_millis(100))
            .unwrap()
            .remove(0);
        let id = std::ffi::CString::new(info.id.0).unwrap();
        let mut printers = Vec::new();
        // SAFETY: immutable CString/fixture buffers and aligned output slots are
        // valid through each exported call; opaque tokens are never dereferenced.
        unsafe {
            for _ in 0..4095 {
                let mut pointer = std::ptr::null_mut();
                assert_eq!(reyin_manager_printer(token, id.as_ptr(), &mut pointer), 0);
                printers.push(pointer);
            }
            let data = reyin_fixtures::input("gradient_400x300.png");
            let mut submitted = std::ptr::without_provenance_mut(123);
            let busy = reyin_printer_submit_sync(
                printers[0],
                cr#"{"format":"png"}"#.as_ptr(),
                data.as_ptr(),
                data.len(),
                cr#"{"copies":1,"mediaSize":{"width":20000,"length":10000}}"#.as_ptr(),
                &mut submitted,
            );
            let jobs = state
                .engine
                .jobs(reyin::JobFilter {
                    limit: 256,
                    ..Default::default()
                })
                .unwrap();
            for job in &jobs {
                state.engine.job_wait(&job.id).unwrap();
            }
            let physical_before_retry = device.printed().len();
            assert_eq!(reyin_printer_free(printers.pop().unwrap()), 0);
            let mut retry = std::ptr::null_mut();
            assert_eq!(
                reyin_printer_submit_sync(
                    printers[0],
                    cr#"{"format":"png"}"#.as_ptr(),
                    data.as_ptr(),
                    data.len(),
                    cr#"{"copies":1,"mediaSize":{"width":20000,"length":10000}}"#.as_ptr(),
                    &mut retry
                ),
                0
            );
            let mut json = std::ptr::null_mut();
            assert_eq!(reyin_job_wait_sync(retry, &mut json), 0);
            assert_eq!(api::reyin_string_free(json), 0);
            let total_jobs = state
                .engine
                .jobs(reyin::JobFilter {
                    limit: 256,
                    ..Default::default()
                })
                .unwrap()
                .len();
            let total_physical = device.printed().len();
            assert_eq!(reyin_manager_free(token), 0);
            assert_eq!(busy, 9);
            assert!(submitted.is_null());
            assert!(jobs.is_empty(), "busy rejection durably accepted a job");
            assert_eq!(physical_before_retry, 0, "busy rejection printed a label");
            assert_eq!(total_jobs, 1);
            assert_eq!(total_physical, 1);
        }
    }

    struct ManagerOwner(*mut ReyinManager);
    impl Drop for ManagerOwner {
        fn drop(&mut self) {
            let _ = reyin_manager_free(self.0);
        }
    }
    fn idle_manager(path: &std::path::Path) -> ManagerOwner {
        let config = std::ffi::CString::new(
            serde_json::json!({"data_dir":path,"mode":"simulator"}).to_string(),
        )
        .unwrap();
        let mut token = std::ptr::null_mut();
        // SAFETY: immutable CString and aligned output remain valid through call.
        assert_eq!(unsafe { reyin_manager_new(config.as_ptr(), &mut token) }, 0);
        ManagerOwner(token)
    }
    unsafe extern "C" fn ignore_event(_: *mut std::ffi::c_void, _: i32, _: *const c_char) {}
    fn idle_sub(token: *mut ReyinManager) -> u64 {
        let mut id = 0;
        // SAFETY: callback ignores userdata and output is writable aligned storage.
        assert_eq!(
            unsafe {
                reyin_manager_subscribe(token, Some(ignore_event), std::ptr::null_mut(), &mut id)
            },
            0
        );
        assert_ne!(id, 0);
        id
    }
    #[test]
    fn subscriptions_bound_counts_validate_owner_and_reclaim_idle_facade_slots() {
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let first = idle_manager(&dir.path().join("first"));
        let second = idle_manager(&dir.path().join("second"));
        for _ in 0..128 {
            let id = idle_sub(first.0);
            assert_eq!(reyin_manager_unsubscribe(second.0, id), 14);
            assert_eq!(
                callback::invoke(|| reyin_manager_unsubscribe(first.0, id)),
                9
            );
            assert_eq!(reyin_manager_unsubscribe(first.0, id), 0);
            assert_eq!(reyin_manager_unsubscribe(first.0, id), 14);
        }
        assert_eq!(
            reyin_manager_unsubscribe(first.0, first.0.addr() as u64),
            14
        );
        assert_eq!(reyin_manager_unsubscribe(first.0, 0), 14);
        let ids: Vec<_> = (0..8).map(|_| idle_sub(first.0)).collect();
        let mut out = 123;
        // SAFETY: no userdata is read; output remains aligned writable storage.
        assert_eq!(
            unsafe {
                reyin_manager_subscribe(first.0, Some(ignore_event), std::ptr::null_mut(), &mut out)
            },
            9
        );
        assert_eq!(out, 0);
        for id in ids {
            assert_eq!(reyin_manager_unsubscribe(first.0, id), 0);
        }
        // SAFETY: null callback is rejected before any worker can run.
        assert_eq!(
            unsafe { reyin_manager_subscribe(first.0, None, std::ptr::null_mut(), &mut out) },
            14
        );
        assert_eq!(out, 0);
        assert_eq!(reyin_manager_unsubscribe(first.0, idle_sub(second.0)), 14);
    }
    #[test]
    fn global_subscription_cap_rolls_back_and_manager_free_releases_children() {
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let managers: Vec<_> = (0..9)
            .map(|i| idle_manager(&dir.path().join(i.to_string())))
            .collect();
        let ids: Vec<_> = managers[..8]
            .iter()
            .map(|m| (0..8).map(|_| idle_sub(m.0)).collect::<Vec<_>>())
            .collect();
        let mut out = 123;
        // SAFETY: callback reads no userdata; output remains valid writable storage.
        assert_eq!(
            unsafe {
                reyin_manager_subscribe(
                    managers[8].0,
                    Some(ignore_event),
                    std::ptr::null_mut(),
                    &mut out,
                )
            },
            9
        );
        assert_eq!(out, 0);
        assert_eq!(reyin_manager_free(managers[0].0), 0);
        for id in &ids[0] {
            assert_eq!(reyin_manager_unsubscribe(managers[0].0, *id), 14);
        }
        let replacement = idle_sub(managers[8].0);
        assert_eq!(reyin_manager_unsubscribe(managers[8].0, replacement), 0);
    }
    struct EventSink {
        owner: usize,
        other: usize,
        id: std::sync::atomic::AtomicU64,
        gate: Arc<TestGate>,
        entered: std::sync::mpsc::Sender<()>,
        completed: std::sync::mpsc::Sender<(i32, [i32; 4], String)>,
    }
    unsafe extern "C" fn event_reentry(
        user: *mut std::ffi::c_void,
        number: i32,
        json: *const c_char,
    ) {
        // SAFETY: EventOwner retains the Arc allocation until external quiescence.
        let sink = unsafe { &*user.cast::<EventSink>() };
        let _ = sink.entered.send(());
        sink.gate.wait();
        let owner = std::ptr::without_provenance_mut(sink.owner);
        let other = std::ptr::without_provenance_mut(sink.other);
        let id = sink.id.load(std::sync::atomic::Ordering::Acquire);
        let results = [
            reyin_manager_free(owner),
            reyin_manager_free(other),
            reyin_manager_unsubscribe(owner, id),
            reyin_manager_unsubscribe(other, id),
        ];
        // SAFETY: borrowed JSON remains immutable through all reentrant calls.
        let text = unsafe { std::ffi::CStr::from_ptr(json) }
            .to_string_lossy()
            .into_owned();
        let _ = sink.completed.send((number, results, text));
    }
    struct EventOwner {
        manager: ManagerOwner,
        sink: Arc<EventSink>,
    }
    impl Drop for EventOwner {
        fn drop(&mut self) {
            self.sink.gate.release();
            let _ = reyin_manager_free(self.manager.0);
        }
    }
    struct EventJoin {
        handle: Option<std::thread::JoinHandle<i32>>,
        gate: Arc<TestGate>,
    }
    impl Drop for EventJoin {
        fn drop(&mut self) {
            self.gate.release();
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }
    #[test]
    fn exported_unsubscribe_and_free_join_active_callbacks_and_reentry_is_busy() {
        let _serial = ABI_HANDLES_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        for free in [false, true] {
            let secondary = idle_manager(&dir.path().join(format!("other-{free}")));
            let primary = idle_manager(&dir.path().join(format!("owner-{free}")));
            let (entered, started) = std::sync::mpsc::channel();
            let (completed, result) = std::sync::mpsc::channel();
            let sink = Arc::new(EventSink {
                owner: primary.0.addr(),
                other: secondary.0.addr(),
                id: std::sync::atomic::AtomicU64::new(0),
                gate: Arc::new(TestGate::default()),
                entered,
                completed,
            });
            let owner = EventOwner {
                manager: primary,
                sink,
            };
            let mut id = 0;
            // SAFETY: stable Arc allocation survives callback/free even on unwind.
            assert_eq!(
                unsafe {
                    reyin_manager_subscribe(
                        owner.manager.0,
                        Some(event_reentry),
                        Arc::as_ptr(&owner.sink).cast_mut().cast(),
                        &mut id,
                    )
                },
                0
            );
            owner
                .sink
                .id
                .store(id, std::sync::atomic::Ordering::Release);
            manager(owner.manager.0)
                .unwrap()
                .engine
                .discover(Duration::from_millis(10))
                .unwrap();
            started.recv_timeout(Duration::from_secs(5)).unwrap();
            let address = owner.manager.0.addr();
            let (done, completion) = std::sync::mpsc::channel();
            let mut joining = EventJoin {
                handle: Some(std::thread::spawn(move || {
                    let token = std::ptr::without_provenance_mut(address);
                    let result = if free {
                        reyin_manager_free(token)
                    } else {
                        reyin_manager_unsubscribe(token, id)
                    };
                    let _ = done.send(result);
                    result
                })),
                gate: owner.sink.gate.clone(),
            };
            let start = std::time::Instant::now();
            loop {
                let stopped = if free {
                    handles()
                        .get::<crate::runtime::Manager>(address, Kind::Manager)
                        .is_err()
                } else {
                    handles()
                        .get::<Subscription>(id as usize, Kind::Subscription)
                        .unwrap()
                        .worker
                        .stopping()
                };
                if stopped {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            }
            assert!(matches!(
                completion.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ));
            owner.sink.gate.release();
            assert_eq!(completion.recv_timeout(Duration::from_secs(5)).unwrap(), 0);
            assert_eq!(joining.handle.take().unwrap().join().unwrap(), 0);
            let (number, reentered, text) = result.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(number, 0);
            assert_eq!(reentered, [9; 4]);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&text).unwrap()["type"],
                "printer-added"
            );
            assert!(matches!(
                result.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ));
            if !free {
                manager(owner.manager.0).unwrap().ensure_open().unwrap();
            }
        }
    }

    #[test]
    fn add_list_and_forget_a_manual_printer() {
        let directory = tempfile::tempdir().unwrap();
        let config = std::ffi::CString::new(
            serde_json::json!({
                "data_dir": directory.path().display().to_string(),
                "mode": "simulator",
            })
            .to_string(),
        )
        .unwrap();
        let mut token = std::ptr::null_mut();
        // SAFETY: test owns immutable config and writable output storage.
        assert_eq!(unsafe { reyin_manager_new(config.as_ptr(), &mut token) }, 0);
        let request = std::ffi::CString::new(
            serde_json::json!({
                "address": {"kind": "sim", "address": "sim:manual-1"},
                "profile_id": "generic-zpl-203",
            })
            .to_string(),
        )
        .unwrap();
        let mut out = std::ptr::null_mut();
        // SAFETY: test owns request and output storage.
        assert_eq!(
            unsafe { reyin_manager_add_manual_sync(token, request.as_ptr(), &mut out) },
            0
        );
        let info: serde_json::Value =
            serde_json::from_slice(unsafe { std::ffi::CStr::from_ptr(out) }.to_bytes()).unwrap();
        let id = info["id"].as_str().unwrap().to_owned();
        assert!(!id.is_empty());
        // SAFETY: string came from reyin_string_free's allocator.
        assert_eq!(crate::api::reyin_string_free(out), 0);

        let mut list = std::ptr::null_mut();
        // SAFETY: test owns output storage.
        assert_eq!(unsafe { reyin_manager_printers_sync(token, &mut list) }, 0);
        let printers: serde_json::Value =
            serde_json::from_slice(unsafe { std::ffi::CStr::from_ptr(list) }.to_bytes()).unwrap();
        assert_eq!(printers.as_array().unwrap().len(), 1);
        // SAFETY: string came from reyin_string_free's allocator.
        assert_eq!(crate::api::reyin_string_free(list), 0);

        let id = std::ffi::CString::new(id).unwrap();
        // SAFETY: test owns the id string.
        assert_eq!(unsafe { reyin_manager_forget_sync(token, id.as_ptr()) }, 0);
        // SAFETY: manager token is live until the free below.
        assert_eq!(reyin_manager_free(token), 0);
    }

    #[cfg(feature = "pdf-worker")]
    #[test]
    fn manager_config_accepts_a_pdf_worker_command() {
        let directory = tempfile::tempdir().unwrap();
        let config = std::ffi::CString::new(
            serde_json::json!({
                "data_dir": directory.path().display().to_string(),
                "mode": "simulator",
                "pdf_input": true,
                "pdf_worker": "/nonexistent/reyin-pdf-worker",
            })
            .to_string(),
        )
        .unwrap();
        let mut token = std::ptr::null_mut();
        // SAFETY: test owns immutable config and writable output storage.
        assert_eq!(unsafe { reyin_manager_new(config.as_ptr(), &mut token) }, 0);
        // SAFETY: token is live until the free below; the worker is spawned only
        // when a PDF is actually opened.
        assert_eq!(reyin_manager_free(token), 0);
    }

    /// SE-AR1: a worker without `pdf_input` would never be used, so the config
    /// is refused instead of silently ignoring it.
    #[cfg(feature = "pdf-worker")]
    #[test]
    fn manager_config_refuses_a_pdf_worker_without_pdf_input() {
        let directory = tempfile::tempdir().unwrap();
        let config = std::ffi::CString::new(
            serde_json::json!({
                "data_dir": directory.path().display().to_string(),
                "mode": "simulator",
                "pdf_worker": "/nonexistent/reyin-pdf-worker",
            })
            .to_string(),
        )
        .unwrap();
        let mut token = std::ptr::null_mut();
        // SAFETY: test owns immutable config and writable output storage.
        assert_eq!(
            unsafe { reyin_manager_new(config.as_ptr(), &mut token) },
            12
        );
        assert!(token.is_null());
    }
}
