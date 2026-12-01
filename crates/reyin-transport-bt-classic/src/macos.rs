//! macOS platform shim: IOBluetooth through the `objc2` bindings.
//!
//! IOBluetooth delivers RFCOMM delegate callbacks on the run loop of the
//! thread that opened the channel, so every channel operation (open, write,
//! close) is dispatched to one dedicated CFRunLoop thread and the delegate
//! bridges callbacks onto Tokio primitives.
//!
//! Delegate lifetime: IOBluetooth does **not** retain the RFCOMM delegate
//! (10.6+), so every delegate carries a self-retain that is released only
//! when the channel-closed callback (or a failed open-complete) has been
//! observed. Each open attempt uses a fresh delegate and a fresh
//! [`DelegateState`], so a late callback from a previous attempt can only
//! touch its own already-dead state and never pollutes a new open.
#![allow(unsafe_code)]

use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CFRunLoop, CFType};
use objc2_io_bluetooth::{
    BluetoothDeviceAddress, IOBluetoothDevice, IOBluetoothRFCOMMChannel,
    IOBluetoothRFCOMMChannelDelegate, IOBluetoothSDPServiceRecord,
};
use reyin_model::transport::{DiscoveredDevice, PermissionKind, TransportError};
use tokio::sync::Notify;

use crate::{
    address::BtAddr,
    backend::Backend,
    discovery::describe,
    sdp::{SPP_SERVICE_CLASS_UUID16, is_printer_candidate, valid_channel},
};

// IOReturn codes, verified against <IOKit/IOReturn.h> in the macOS SDK.
// `iokit_common_err(x) = sys_iokit | sub_iokit_common | x` with
// `sys_iokit = 0xE0000000` and `sub_iokit_common = 0`.
const K_IO_RETURN_SUCCESS: i32 = 0;
const K_IO_RETURN_NO_DEVICE: i32 = 0xE000_02C0_u32.cast_signed();
const K_IO_RETURN_NOT_PRIVILEGED: i32 = 0xE000_02C1_u32.cast_signed();
const K_IO_RETURN_NOT_OPEN: i32 = 0xE000_02CD_u32.cast_signed();
const K_IO_RETURN_BUSY: i32 = 0xE000_02D5_u32.cast_signed();
const K_IO_RETURN_TIMEOUT: i32 = 0xE000_02D6_u32.cast_signed();
const K_IO_RETURN_OFFLINE: i32 = 0xE000_02D7_u32.cast_signed();
const K_IO_RETURN_NOT_PERMITTED: i32 = 0xE000_02E2_u32.cast_signed();

/// How long an RFCOMM open (page + SDP + channel negotiation) may take.
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a single asynchronous channel write may wait for completion.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// `read` length cap; callers retain leftovers through the transport core.
const MAX_READ: usize = 16 * 1024;

/// Bound for the incoming byte buffer; a peer that floods the link tears the
/// transport down instead of growing memory without limit.
const MAX_INCOMING: usize = 64 * 1024;

fn map_ioreturn(code: i32) -> TransportError {
    match code {
        K_IO_RETURN_SUCCESS => {
            TransportError::Io(std::io::Error::other("map_ioreturn called on success"))
        }
        // TCC denial (macOS Ventura and later) and privilege errors.
        K_IO_RETURN_NOT_PERMITTED | K_IO_RETURN_NOT_PRIVILEGED => {
            TransportError::Permission(PermissionKind::Bluetooth)
        }
        K_IO_RETURN_NO_DEVICE | K_IO_RETURN_OFFLINE | K_IO_RETURN_NOT_OPEN => TransportError::Gone,
        K_IO_RETURN_BUSY => TransportError::Busy("IOBluetooth device busy".into()),
        K_IO_RETURN_TIMEOUT => TransportError::Timeout,
        other => TransportError::Io(std::io::Error::other(format!(
            "IOBluetooth error 0x{other:08X}"
        ))),
    }
}

fn map_ioreturn_unit(code: i32) -> Result<(), TransportError> {
    if code == K_IO_RETURN_SUCCESS {
        Ok(())
    } else {
        Err(map_ioreturn(code))
    }
}

// ---------------------------------------------------------------------------
// Dedicated run-loop thread.
// ---------------------------------------------------------------------------

/// Pointer to the run loop of the dedicated IOBluetooth thread.
///
/// `objc2-core-foundation` marks `CFRunLoop` as not thread-safe for general
/// use, but CoreFoundation documents that `CFRunLoopPerformBlock`,
/// `CFRunLoopWakeUp` and `CFRunLoopStop` may be called from any thread.
struct RunLoopPtr(&'static CFRunLoop);
// SAFETY: the run loop is owned by the dedicated thread, which never exits,
// and the only cross-thread operations are the documented thread-safe ones.
unsafe impl Send for RunLoopPtr {}
unsafe impl Sync for RunLoopPtr {}

/// The run loop all IOBluetooth channel operations run on.
fn run_loop() -> &'static CFRunLoop {
    static RUN_LOOP: OnceLock<RunLoopPtr> = OnceLock::new();
    RUN_LOOP
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel(0);
            std::thread::Builder::new()
                .name("reyin-bt-runloop".into())
                .spawn(move || {
                    let current = CFRunLoop::current().expect("current CFRunLoop");
                    // SAFETY: the run loop object lives until the process
                    // ends; the owning thread never exits.
                    let leaked: &'static CFRunLoop = unsafe { &*(&*current as *const CFRunLoop) };
                    let _ = tx.send(RunLoopPtr(leaked));
                    CFRunLoop::run();
                })
                .expect("spawn IOBluetooth run-loop thread");
            rx.recv().expect("IOBluetooth run-loop handoff")
        })
        .0
}

/// Run `task` on the dedicated run-loop thread.
fn run_on_loop<F>(task: F)
where
    F: FnOnce() + Send + 'static,
{
    // `CFRunLoopPerformBlock` runs the block exactly once, but `block2`
    // requires `Fn`; the `Mutex` makes the single call sound.
    let slot = Mutex::new(Some(task));
    let run_loop = run_loop();
    let block = RcBlock::new(move || {
        let task = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("run-loop block called more than once");
        task();
    });
    // SAFETY: `CFRunLoopPerformBlock` retains the block and invokes it once on
    // the run-loop thread; the block owns its captures.
    let mode: Option<&CFType> =
        unsafe { objc2_core_foundation::kCFRunLoopDefaultMode }.map(|m| &**m);
    unsafe { run_loop.perform_block(mode, Some(&block)) };
    run_loop.wake_up();
}

// ---------------------------------------------------------------------------
// Delegate bridging IOBluetooth callbacks onto Tokio primitives.
// ---------------------------------------------------------------------------

/// Per-open-attempt state shared with the delegate through its ivars.
///
/// A fresh state is created for every open attempt, so a late callback from a
/// previous attempt only ever touches its own state, which no waiter reads
/// anymore. Within one attempt, `open_recorded` makes open-complete
/// first-writer-wins.
struct DelegateState {
    /// Self-retain keeping the delegate alive until the channel-closed
    /// callback (or a failed open-complete) has been observed; IOBluetooth
    /// does not retain the delegate. Releases are deferred to a later
    /// run-loop turn so the object outlives the callback that dropped the
    /// last reference.
    self_retain: Mutex<Option<Retained<RfcommDelegate>>>,
    open: Mutex<Option<Result<SendObj<IOBluetoothRFCOMMChannel>, i32>>>,
    open_recorded: AtomicBool,
    open_notify: Notify,
    incoming: Mutex<VecDeque<u8>>,
    incoming_notify: Notify,
    closed: AtomicBool,
    /// Set when the incoming buffer overflows; the link is torn down
    /// (operations return `Gone`, which the transport core maps to
    /// `LinkState::Down`).
    teardown: AtomicBool,
}

impl DelegateState {
    fn new() -> Self {
        Self {
            self_retain: Mutex::new(None),
            open: Mutex::new(None),
            open_recorded: AtomicBool::new(false),
            open_notify: Notify::new(),
            incoming: Mutex::new(VecDeque::new()),
            incoming_notify: Notify::new(),
            closed: AtomicBool::new(false),
            teardown: AtomicBool::new(false),
        }
    }

    /// Install the delegate's self-retain. No-op once the delegate has been
    /// released (a released delegate is dead and must not resurrect).
    fn install_self_retain(&self, delegate: &Retained<RfcommDelegate>) {
        let mut slot = self
            .self_retain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(delegate.clone());
        }
    }

    /// Drop the self-retain on a later run-loop turn, after the current
    /// callback has returned. Idempotent.
    fn release_self(&self) {
        let delegate = self
            .self_retain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(delegate) = delegate {
            // The releasing callback is executing a method on the delegate;
            // freeing it now could deallocate `self` under the call. Hand the
            // reference to a block that runs on a later run-loop turn.
            run_on_loop(move || drop(delegate));
        }
    }

    fn record_open_complete(&self, outcome: Result<SendObj<IOBluetoothRFCOMMChannel>, i32>) {
        // First writer wins: a duplicate (or stale same-attempt) callback
        // must not overwrite a completed open.
        if self.open_recorded.swap(true, Ordering::AcqRel) {
            return;
        }
        if outcome.is_err() {
            // A failed open delivers no further callbacks; the delegate can
            // die as soon as this one returns.
            self.release_self();
        }
        *self
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
        self.open_notify.notify_waiters();
    }

    fn record_closed(&self) {
        self.closed.store(true, Ordering::Release);
        self.incoming_notify.notify_waiters();
        self.open_notify.notify_waiters();
        // The channel can no longer fire callbacks; release the self-retain.
        self.release_self();
    }

    /// Buffer incoming bytes. Returns `false` (and tears the link down) when
    /// the bounded buffer would overflow.
    fn push_incoming(&self, bytes: &[u8]) -> bool {
        if self.teardown.load(Ordering::Acquire) {
            return false;
        }
        let mut incoming = self
            .incoming
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if incoming.len().saturating_add(bytes.len()) > MAX_INCOMING {
            drop(incoming);
            self.teardown.store(true, Ordering::Release);
            self.incoming_notify.notify_waiters();
            return false;
        }
        incoming.extend(bytes);
        self.incoming_notify.notify_waiters();
        true
    }

    fn dead(&self) -> bool {
        self.teardown.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire)
    }
}

/// Completion slot for one `writeAsync`; the buffer stays alive in here until
/// the delegate reports the write complete.
struct WriteCompletion {
    result: Mutex<Option<i32>>,
    notify: Notify,
    _buf: Vec<u8>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = Arc<DelegateState>]
    struct RfcommDelegate;

    impl RfcommDelegate {
        #[unsafe(method(rfcommChannelOpenComplete:status:))]
        unsafe fn channel_open_complete(
            &self,
            channel: Option<&IOBluetoothRFCOMMChannel>,
            status: i32,
        ) {
            let state = self.ivars();
            let outcome = if status == K_IO_RETURN_SUCCESS {
                match channel {
                    // SAFETY: the channel is alive for the callback's duration.
                    Some(channel) => unsafe {
                        Retained::retain(channel as *const IOBluetoothRFCOMMChannel as *mut _)
                    }
                    .map(SendObj)
                    .ok_or(status),
                    None => Err(status),
                }
            } else {
                Err(status)
            };
            state.record_open_complete(outcome);
        }

        #[unsafe(method(rfcommChannelData:data:length:))]
        unsafe fn channel_data(
            &self,
            _channel: Option<&IOBluetoothRFCOMMChannel>,
            data: *mut c_void,
            length: usize,
        ) {
            if length > 0 && !data.is_null() {
                // SAFETY: IOBluetooth hands us `length` readable bytes at `data`.
                let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length) };
                self.ivars().push_incoming(bytes);
            }
        }

        #[unsafe(method(rfcommChannelClosed:))]
        unsafe fn channel_closed(&self, _channel: Option<&IOBluetoothRFCOMMChannel>) {
            self.ivars().record_closed();
        }

        #[unsafe(method(rfcommChannelWriteComplete:refcon:status:))]
        unsafe fn channel_write_complete(
            &self,
            _channel: Option<&IOBluetoothRFCOMMChannel>,
            refcon: *mut c_void,
            status: i32,
        ) {
            if refcon.is_null() {
                return;
            }
            // SAFETY: `refcon` came from `Arc::into_raw` in `write_all`; taking it
            // back balances that reference.
            let completion = unsafe { Arc::from_raw(refcon as *const WriteCompletion) };
            let mut result = completion
                .result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if result.is_none() {
                *result = Some(status);
            }
            drop(result);
            completion.notify.notify_waiters();
        }
    }

    unsafe impl NSObjectProtocol for RfcommDelegate {}

    unsafe impl IOBluetoothRFCOMMChannelDelegate for RfcommDelegate {}
);

fn new_delegate(state: &Arc<DelegateState>) -> Option<Retained<RfcommDelegate>> {
    let object = RfcommDelegate::alloc().set_ivars(Arc::clone(state));
    // SAFETY: NSObject's designated initializer; the ivars were set above so
    // the macro's drop machinery sees a fully initialized object.
    let delegate: Option<Retained<RfcommDelegate>> = unsafe { msg_send![super(object), init] };
    if let Some(delegate) = &delegate {
        state.install_self_retain(delegate);
    }
    delegate
}

// ---------------------------------------------------------------------------
// IOBluetooth calls.
// ---------------------------------------------------------------------------

/// Find the SPP service record of a paired device and extract its RFCOMM
/// channel number through SDP.
///
/// Runs on a blocking thread: the SDP query can block for seconds on a
/// paging device and must not stall the executor.
fn resolve_channel_blocking(device: &IOBluetoothDevice) -> Option<u8> {
    // SAFETY: `device` is a valid live object; the returned array is retained.
    let services = unsafe { device.services() }?;
    for index in 0..services.count() {
        let object = services.objectAtIndex(index);
        let Some(record) = object.downcast_ref::<IOBluetoothSDPServiceRecord>() else {
            continue;
        };
        // SAFETY: `channel` is a valid out pointer for the call's duration.
        let mut channel = 0u8;
        let status = unsafe { record.getRFCOMMChannelID(&mut channel) };
        if status == K_IO_RETURN_SUCCESS && valid_channel(channel) {
            return Some(channel);
        }
    }
    None
}

async fn resolve_channel(device: SendObj<IOBluetoothDevice>) -> Option<u8> {
    tokio::task::spawn_blocking(move || {
        let device = &device;
        resolve_channel_blocking(&device.0)
    })
    .await
    .unwrap_or(None)
}

/// Whether any of the device's SDP service records offers SPP (service class
/// UUID `0x1101`). Devices that only expose non-SPP RFCOMM records are still
/// kept when their Class of Device major class is `Imaging`, via
/// `is_printer_candidate`.
fn has_spp_service_blocking(device: &IOBluetoothDevice) -> bool {
    // SAFETY: `device` is a valid live object; the returned array is retained.
    let Some(services) = (unsafe { device.services() }) else {
        return false;
    };
    for index in 0..services.count() {
        let object = services.objectAtIndex(index);
        let Some(record) = object.downcast_ref::<IOBluetoothSDPServiceRecord>() else {
            continue;
        };
        // SAFETY: reads a property of a live object.
        if unsafe { record.matchesUUID16(SPP_SERVICE_CLASS_UUID16) } {
            return true;
        }
    }
    false
}

async fn has_spp_service(device: SendObj<IOBluetoothDevice>) -> bool {
    tokio::task::spawn_blocking(move || {
        let device = &device;
        has_spp_service_blocking(&device.0)
    })
    .await
    .unwrap_or(false)
}

fn device_for(addr: BtAddr) -> Result<SendObj<IOBluetoothDevice>, TransportError> {
    let raw = BluetoothDeviceAddress { data: addr.bytes() };
    // SAFETY: `raw` outlives the call; the returned object is retained.
    let device = unsafe { IOBluetoothDevice::deviceWithAddress(&raw) };
    device.map(SendObj).ok_or(TransportError::Gone)
}

/// Open an RFCOMM channel on the run-loop thread and wait for the delegate's
/// open-complete callback.
async fn open_channel(
    device: SendObj<IOBluetoothDevice>,
    channel_id: u8,
    delegate: SendObj<RfcommDelegate>,
    state: Arc<DelegateState>,
) -> Result<SendObj<IOBluetoothRFCOMMChannel>, TransportError> {
    let wait_state = Arc::clone(&state);
    run_on_loop(move || {
        let device = &device;
        let delegate = &delegate;
        let proto = ProtocolObject::<dyn IOBluetoothRFCOMMChannelDelegate>::from_ref(&*delegate.0);
        // SAFETY: `ProtocolObject` is `AnyObject` internally.
        let delegate: &AnyObject = unsafe { &*std::ptr::from_ref(proto).cast::<AnyObject>() };
        // SAFETY: runs on the run-loop thread; the channel out parameter is
        // filled through the delegate callback.
        let status = unsafe {
            device
                .0
                .openRFCOMMChannelAsync_withChannelID_delegate(None, channel_id, Some(delegate))
        };
        if status != K_IO_RETURN_SUCCESS {
            state.record_open_complete(Err(status));
        }
    });

    let wait = async {
        let state = wait_state;
        let notified = state.open_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        loop {
            if let Some(outcome) = state
                .open
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                return match outcome {
                    Ok(channel) => Ok(channel),
                    Err(code) => Err(map_ioreturn(code)),
                };
            }
            if state.closed.load(Ordering::Acquire) {
                return Err(TransportError::Gone);
            }
            notified.as_mut().await;
            let _ = notified.as_mut().enable();
        }
    };
    match tokio::time::timeout(OPEN_TIMEOUT, wait).await {
        Ok(result) => result,
        // The open may still complete later; the delegate's self-retain keeps
        // it alive until its own callback (which releases the self-retain)
        // has run, so dropping the attempt here is safe.
        Err(_) => Err(TransportError::Timeout),
    }
}

// ---------------------------------------------------------------------------
// Discovery.
// ---------------------------------------------------------------------------

pub(crate) async fn discover() -> Result<Vec<DiscoveredDevice>, TransportError> {
    // Collect retained device handles first; the NSArray is not Send and must
    // not live across the blocking SDP queries below.
    let mut candidates: Vec<(BtAddr, SendObj<IOBluetoothDevice>)> = Vec::new();
    {
        // SAFETY: class method returning a retained array of IOBluetoothDevice.
        let Some(devices) = (unsafe { IOBluetoothDevice::pairedDevices() }) else {
            return Ok(Vec::new());
        };
        for index in 0..devices.count() {
            let object = devices.objectAtIndex(index);
            let Some(device) = object.downcast_ref::<IOBluetoothDevice>() else {
                continue;
            };
            // SAFETY: property reads on a live object.
            if !unsafe { device.isPaired() } {
                continue;
            }
            let raw_addr = unsafe { device.getAddress() };
            if raw_addr.is_null() {
                continue;
            }
            // SAFETY: `getAddress` returned a live pointer to a struct of 6 bytes.
            let bytes = unsafe { (*raw_addr).data };
            // SAFETY: the device is alive for the iteration's duration.
            let Some(retained) =
                (unsafe { Retained::retain(device as *const IOBluetoothDevice as *mut _) })
            else {
                continue;
            };
            candidates.push((BtAddr::new(bytes), SendObj(retained)));
        }
    }

    let mut found = Vec::new();
    for (addr, device) in candidates {
        let has_spp = has_spp_service(device.clone()).await;
        // SAFETY: property reads on a live object.
        let cod = unsafe { device.0.classOfDevice() };
        let cod = (cod != 0).then_some(cod);
        if !is_printer_candidate(has_spp, cod) {
            continue;
        }
        // SAFETY: property read on a live object.
        let name = Some(unsafe { device.0.name() }.to_string());
        found.push(describe(addr, name, None));
    }
    Ok(found)
}

// ---------------------------------------------------------------------------
// Backend.
// ---------------------------------------------------------------------------

/// IOBluetooth objects are documented thread-safe; this wrapper lets them
/// cross thread boundaries while every actual method call happens on the
/// dedicated run-loop thread.
struct SendObj<T>(Retained<T>);

impl<T: objc2::Message> Clone for SendObj<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> std::ops::Deref for SendObj<T> {
    type Target = Retained<T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

// SAFETY: see the wrapper's documentation; the contained objects are only
// used on the run-loop thread or from threads where IOBluetooth permits it,
// and shared access is serialized through the owning `Mutex`es.
unsafe impl<T> Send for SendObj<T> {}
unsafe impl<T> Sync for SendObj<T> {}

/// Raw pointer crossing to the run-loop thread; ownership rules live with
/// the `Arc` it points to.
struct SendPtr<T>(*mut T);
// SAFETY: the pointer is produced by `Arc::into_raw` and consumed exactly
// once on the run-loop thread.
unsafe impl<T> Send for SendPtr<T> {}
unsafe impl<T> Sync for SendPtr<T> {}

/// One open attempt: a fresh delegate bound to a fresh state.
struct OpenAttempt {
    state: Arc<DelegateState>,
    delegate: SendObj<RfcommDelegate>,
    channel_id: u8,
}

impl OpenAttempt {
    fn new(channel_id: u8) -> Result<Self, TransportError> {
        let state = Arc::new(DelegateState::new());
        let delegate = SendObj(new_delegate(&state).ok_or_else(|| {
            TransportError::Io(std::io::Error::other("allocate RFCOMM delegate"))
        })?);
        Ok(Self {
            state,
            delegate,
            channel_id,
        })
    }

    async fn run(
        &self,
        device: SendObj<IOBluetoothDevice>,
    ) -> Result<SendObj<IOBluetoothRFCOMMChannel>, TransportError> {
        open_channel(
            device,
            self.channel_id,
            self.delegate.clone(),
            Arc::clone(&self.state),
        )
        .await
    }
}

pub(crate) async fn open(
    addr: BtAddr,
    cached: Option<u8>,
) -> Result<Box<dyn Backend>, TransportError> {
    let device = device_for(addr)?;

    // Try the cached channel first, then SDP; a failed cached open retries
    // with a freshly resolved channel. Each attempt gets its own delegate and
    // state so late callbacks from a failed attempt cannot pollute the retry.
    let cached = cached.filter(|channel| valid_channel(*channel));
    let mut attempt = cached;
    loop {
        let channel_id = match attempt {
            Some(channel) => channel,
            None => resolve_channel(device.clone())
                .await
                .ok_or_else(|| TransportError::Pipe("no SPP service record".into()))?,
        };
        let open_attempt = OpenAttempt::new(channel_id)?;
        let outcome = open_attempt.run(device.clone()).await;
        match outcome {
            Ok(channel) => {
                return Ok(Box::new(MacBackend {
                    channel_id,
                    // The delegate's callbacks write to the attempt's state;
                    // the backend must keep watching that same state.
                    state: Arc::clone(&open_attempt.state),
                    delegate: open_attempt.delegate.clone(),
                    device,
                    channel: Mutex::new(Some(channel)),
                }));
            }
            Err(error) => {
                if attempt.is_some() && cached.is_some() {
                    attempt = None;
                    continue;
                }
                return Err(error);
            }
        }
    }
}

struct MacBackend {
    /// The RFCOMM channel this link opened on; reported to the provider's
    /// SDP channel cache.
    channel_id: u8,
    state: Arc<DelegateState>,
    /// Held until the backend drops; the delegate's self-retain covers the
    /// window between this drop and the final channel-closed callback. Never
    /// read: holding the reference is the point.
    #[allow(dead_code)]
    delegate: SendObj<RfcommDelegate>,
    device: SendObj<IOBluetoothDevice>,
    channel: Mutex<Option<SendObj<IOBluetoothRFCOMMChannel>>>,
}

// SAFETY: all contained IOBluetooth objects are only used on the dedicated
// run-loop thread; awaited code only touches the Rust-side shared state.
unsafe impl Send for MacBackend {}

#[async_trait]
impl Backend for MacBackend {
    async fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError> {
        if data.len() > u16::MAX as usize {
            return Err(TransportError::Pipe(
                "RFCOMM write exceeds u16 length".into(),
            ));
        }
        if self.state.dead() {
            return Err(TransportError::Gone);
        }
        let channel = {
            let channel = self
                .channel
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            channel.clone().ok_or(TransportError::Gone)?
        };
        let completion = Arc::new(WriteCompletion {
            result: Mutex::new(None),
            notify: Notify::new(),
            _buf: data.to_vec(),
        });
        // SAFETY: an extra strong reference is handed to the write callback,
        // which balances it with `Arc::from_raw`.
        let raw = SendPtr(Arc::into_raw(Arc::clone(&completion)) as *mut WriteCompletion);
        let wait_completion = Arc::clone(&completion);
        run_on_loop(move || {
            let channel = &channel;
            let completion = &completion;
            let raw = &raw;
            // SAFETY: `completion._buf` outlives the write (owned by `raw`);
            // the refcon pointer is passed back to the delegate.
            let status = unsafe {
                channel.0.writeAsync_length_refcon(
                    completion._buf.as_ptr() as *mut c_void,
                    completion._buf.len() as u16,
                    raw.0.cast(),
                )
            };
            if status != K_IO_RETURN_SUCCESS {
                // The delegate callback will not fire; take the reference
                // back ourselves.
                let completion = unsafe { Arc::from_raw(raw.0) };
                let mut result = completion
                    .result
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if result.is_none() {
                    *result = Some(status);
                }
                drop(result);
                completion.notify.notify_waiters();
            }
        });

        let state = Arc::clone(&self.state);
        let wait = async {
            let completion = wait_completion;
            let notified = completion.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            loop {
                {
                    let result = completion
                        .result
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(code) = *result {
                        return map_ioreturn_unit(code);
                    }
                }
                if state.dead() {
                    return Err(TransportError::Gone);
                }
                notified.as_mut().await;
                let _ = notified.as_mut().enable();
            }
        };
        tokio::time::timeout(WRITE_TIMEOUT, wait)
            .await
            .map_err(|_| TransportError::Timeout)?
    }

    async fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>, TransportError> {
        let len = len.min(MAX_READ);
        let now = tokio::time::Instant::now();
        // Saturate instead of panicking on absurd (> ~30 year) timeouts.
        let deadline = now
            .checked_add(timeout)
            .unwrap_or(now + Duration::from_secs(60 * 60 * 24 * 365 * 30));
        loop {
            if self.state.dead() {
                return Err(TransportError::Gone);
            }
            {
                let mut incoming = self
                    .state
                    .incoming
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !incoming.is_empty() {
                    let n = incoming.len().min(len);
                    return Ok(incoming.drain(..n).collect());
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let notified = self.state.incoming_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                // Re-check after arming so a callback racing the arm is seen
                // either by the check or by the notification.
                let mut incoming = self
                    .state
                    .incoming
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !incoming.is_empty() {
                    let n = incoming.len().min(len);
                    return Ok(incoming.drain(..n).collect());
                }
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                return Ok(Vec::new());
            }
        }
    }

    async fn reopen(&mut self) -> Result<(), TransportError> {
        {
            let channel = self
                .channel
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let device = SendObj(self.device.0.clone());
            run_on_loop(move || {
                let channel = &channel;
                let device = &device;
                if let Some(channel) = channel {
                    // SAFETY: live object, called on the run-loop thread.
                    unsafe { channel.0.closeChannel() };
                }
                // SAFETY: live object.
                unsafe { device.0.closeConnection() };
            });
        }
        // Fresh state and delegate for the new channel; the old delegate
        // stays alive through its own self-retain until its channel-closed
        // callback runs, so its late callbacks land in this backend's old
        // (now unread) state.
        let channel_id = resolve_channel(self.device.clone())
            .await
            .ok_or_else(|| TransportError::Pipe("no SPP service record on reopen".into()))?;
        let attempt = OpenAttempt::new(channel_id)?;
        let channel = attempt.run(self.device.clone()).await?;
        self.state = Arc::clone(&attempt.state);
        self.delegate = attempt.delegate.clone();
        self.channel_id = channel_id;
        *self
            .channel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(channel);
        Ok(())
    }

    fn resolved_channel(&self) -> Option<u8> {
        Some(self.channel_id)
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        let channel = self
            .channel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let device = SendObj(self.device.0.clone());
        run_on_loop(move || {
            let channel = &channel;
            let device = &device;
            if let Some(channel) = channel {
                // SAFETY: live object, called on the run-loop thread.
                unsafe { channel.0.closeChannel() };
            }
            // SAFETY: live object.
            unsafe { device.0.closeConnection() };
        });
        // The channel-closed callback will release the delegate's self-retain
        // before the delegate dies; the backend may be dropped before that
        // callback runs, which is safe for exactly that reason.
        self.state.closed.store(true, Ordering::Release);
        self.state.incoming_notify.notify_waiters();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn state_with_incoming(fill: usize) -> Arc<DelegateState> {
        let state = Arc::new(DelegateState::new());
        state
            .incoming
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(std::iter::repeat_n(0xAB, fill));
        state
    }

    #[test]
    fn open_complete_is_first_writer_wins() {
        let state = DelegateState::new();
        state.record_open_complete(Err(7));
        // A duplicate (or stale same-attempt) callback must not overwrite.
        state.record_open_complete(Err(9));
        let open = state
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(matches!(*open, Some(Err(7))));
        assert!(state.open_recorded.load(Ordering::Acquire));
    }

    #[test]
    fn incoming_accepts_up_to_the_cap() {
        let state = DelegateState::new();
        assert!(state.push_incoming(&[0u8; MAX_INCOMING - 1]));
        assert!(state.push_incoming(&[0u8; 1]));
        assert_eq!(
            state
                .incoming
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            MAX_INCOMING
        );
        // One more byte overflows: teardown, nothing buffered.
        assert!(!state.push_incoming(&[0u8; 1]));
        assert!(state.dead());
        // Further pushes are refused.
        assert!(!state.push_incoming(&[0u8; 1]));
    }

    #[test]
    fn incoming_single_chunk_overflow_tears_down() {
        let state = DelegateState::new();
        assert!(!state.push_incoming(&[0u8; MAX_INCOMING + 1]));
        assert!(state.dead());
    }

    #[test]
    fn teardown_marks_state_dead_without_closing() {
        let state = DelegateState::new();
        assert!(!state.dead());
        assert!(!state.push_incoming(&[0u8; MAX_INCOMING + 1]));
        assert!(state.teardown.load(Ordering::Acquire));
        assert!(!state.closed.load(Ordering::Acquire));
    }

    #[test]
    fn fresh_states_are_isolated_between_attempts() {
        // A late callback from a previous attempt can only touch its own
        // state: the new attempt has a fresh one.
        let stale = state_with_incoming(MAX_INCOMING);
        let fresh = Arc::new(DelegateState::new());
        stale.record_closed();
        assert!(fresh.push_incoming(&[1, 2, 3]));
        assert!(fresh.push_incoming(&[4]));
    }
}
