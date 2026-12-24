//! Bluetooth LE over the bridge: [`BridgeBle`] implements `reyin_transport_ble::HostBle` with
//! CoreBluetooth (the Swift host) behind it. It is a new implementation of the one trait, not a
//! new owner of anything: the transport core above it keeps chunking, pacing and buffering, and
//! the native side keeps only the live radio sessions, keyed by the tokens Rust reserves.
//!
//! The requests and the reading of replies are `reyin_transport_ble::host_codec`, the one wire
//! the C ABI shares. Everything the native side returns comes from a nearby device and is
//! untrusted: collections are capped at [`MAX_ITEMS`], payloads at [`MAX_PAYLOAD`] bytes, texts
//! are cleaned, and nothing native is ever shown as an error (only the fixed categories cross).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use reyin_model::transport::{PermissionKind, TransportError};
use reyin_target::NativeError;
use reyin_transport_ble::host_codec::lenient::{self, MAX_ID_BYTES, plain};
use reyin_transport_ble::host_codec::{self as wire, op};
use reyin_transport_ble::{DiscoveredPeripheral, GattService, HostBle, HostConnection, WriteKind};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::bridge::{DEADLINE, HostVtable};
use crate::host::BridgeHost;

pub use lenient::MAX_PAYLOAD;
pub use wire::MAX_ITEMS;
/// The most connections open or being opened at once.
pub const MAX_LINKS: usize = 8;
/// Notifications held for the transport core; a flood past this is dropped.
const NOTIFY_QUEUE: usize = 256;
/// The scan's own timeout is the native side's; the host answers a little later than that.
const SCAN_SLACK: Duration = Duration::from_secs(5);

struct Link {
    /// False while the connect request is in flight: no notification is taken yet.
    live: bool,
    notify: mpsc::Sender<Vec<u8>>,
    down: watch::Sender<bool>,
}

fn links() -> MutexGuard<'static, HashMap<u64, Link>> {
    static LINKS: OnceLock<Mutex<HashMap<u64, Link>>> = OnceLock::new();
    LINKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Connection tokens: process-wide, reserved by Rust before the connect request, never reused.
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Ends the link `token`: it is forgotten and its watchers see the link go down. Returns whether
/// the link was live. A token that is not (or no longer) registered ends nothing.
fn end(token: u64) -> Option<bool> {
    let link = links().remove(&token)?;
    link.down.send_replace(true);
    Some(link.live)
}

fn is_live(token: u64) -> bool {
    links().get(&token).is_some_and(|link| link.live)
}

fn fixed(error: NativeError) -> TransportError {
    match error {
        NativeError::Timeout => TransportError::Timeout,
        NativeError::Gone | NativeError::Cancelled => TransportError::Gone,
        NativeError::Busy => TransportError::Busy("host busy".into()),
        NativeError::Permission => TransportError::Permission(PermissionKind::Bluetooth),
        NativeError::Internal => TransportError::Io(std::io::Error::other("host request failed")),
    }
}

fn rejected() -> TransportError {
    TransportError::Io(std::io::Error::other("invalid host reply"))
}

/// The one-way request that closes the native link of `token`.
fn disconnect(token: u64) -> Value {
    json!(wire::on_connection(op::DISCONNECT, None, token))
}

/// Sends `body` and waits for the answer, at most `limit`. A late answer is dropped, and the
/// native operation is told to stop (dropping the future cancels the request).
async fn ask(host: &BridgeHost, body: Value, limit: Duration) -> Result<Value, TransportError> {
    match tokio::time::timeout(limit, host.ask(&body)).await {
        Ok(answer) => answer.map_err(fixed),
        Err(_) => Err(TransportError::Timeout),
    }
}

/// The host Bluetooth LE backend of the phone app.
pub struct BridgeBle {
    host: BridgeHost,
}

impl BridgeBle {
    /// A backend over the same native host as `host`.
    #[must_use]
    pub fn new(host: &BridgeHost) -> Self {
        Self { host: host.clone() }
    }

    /// A backend over `vtable`, or `None` when its version is not [`crate::BRIDGE_VERSION`].
    #[must_use]
    pub fn from_vtable(vtable: HostVtable) -> Option<Self> {
        BridgeHost::new(vtable).map(|host| Self { host })
    }
}

#[async_trait]
impl HostBle for BridgeBle {
    async fn scan(
        &self,
        service_filter: &[Uuid],
        timeout: Duration,
    ) -> Result<Vec<DiscoveredPeripheral>, TransportError> {
        if service_filter.len() > MAX_ITEMS {
            return Err(TransportError::Unsupported);
        }
        let millis = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .clamp(1, wire::MAX_SCAN_MS);
        let body = json!(wire::scan(None, service_filter, millis));
        let reply = ask(&self.host, body, Duration::from_millis(millis) + SCAN_SLACK).await?;
        lenient::scan(&reply).ok_or_else(rejected)
    }

    async fn connect(&self, id: &str) -> Result<Arc<dyn HostConnection>, TransportError> {
        if !plain(id, MAX_ID_BYTES) {
            return Err(TransportError::Unsupported);
        }
        // The session ends the token when it is dropped: a failed, timed out or cancelled
        // connect leaves nothing behind, and a late native notification finds no token.
        let session = Session::reserve(&self.host)?;
        let body = json!(wire::connect(None, id, session.token));
        ask(&self.host, body, DEADLINE).await?;
        // A disconnect that arrived while connecting has already ended the token.
        let mut links = links();
        let link = links.get_mut(&session.token).ok_or(TransportError::Gone)?;
        link.live = true;
        drop(links);
        Ok(Arc::new(session))
    }
}

/// One open connection: the token, the notifications waiting for the transport core, and the
/// link-down signal.
struct Session {
    host: BridgeHost,
    token: u64,
    notifications: Mutex<Option<mpsc::Receiver<Vec<u8>>>>,
    down: watch::Receiver<bool>,
}

impl Session {
    fn reserve(host: &BridgeHost) -> Result<Self, TransportError> {
        let mut links = links();
        if links.len() >= MAX_LINKS {
            return Err(TransportError::Busy(
                "too many Bluetooth connections".into(),
            ));
        }
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        let (notify, notifications) = mpsc::channel(NOTIFY_QUEUE);
        let (down, down_watch) = watch::channel(false);
        links.insert(
            token,
            Link {
                live: false,
                notify,
                down,
            },
        );
        Ok(Self {
            host: host.clone(),
            token,
            notifications: Mutex::new(Some(notifications)),
            down: down_watch,
        })
    }

    async fn call(&self, request: impl Serialize) -> Result<Value, TransportError> {
        if !is_live(self.token) {
            return Err(TransportError::Gone);
        }
        ask(&self.host, json!(request), DEADLINE).await
    }

    /// A request that names only this connection.
    async fn call_simple(&self, op: &'static str) -> Result<Value, TransportError> {
        self.call(wire::on_connection(op, None, self.token)).await
    }

    /// A request answered by an empty object.
    async fn call_unit(&self, request: impl Serialize) -> Result<(), TransportError> {
        let reply = self.call(request).await?;
        reply.is_object().then_some(()).ok_or_else(rejected)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Dropped without a disconnect: the radio link must not stay open for nobody. This holds
        // for a connect dropped after the native side already answered ok (the token is still
        // registered, not yet live), so the native side is told whenever the token was there.
        if end(self.token).is_some() {
            self.host.tell(&disconnect(self.token));
        }
    }
}

#[async_trait]
impl HostConnection for Session {
    async fn discover(&self) -> Result<Vec<GattService>, TransportError> {
        let reply = self.call_simple(op::DISCOVER).await?;
        lenient::discover(&reply).ok_or_else(rejected)
    }

    async fn subscribe(&self, characteristic: Uuid) -> Result<(), TransportError> {
        let request = wire::on_characteristic(op::SUBSCRIBE, None, self.token, characteristic);
        self.call_unit(request).await
    }

    async fn unsubscribe(&self, characteristic: Uuid) -> Result<(), TransportError> {
        let request = wire::on_characteristic(op::UNSUBSCRIBE, None, self.token, characteristic);
        self.call_unit(request).await
    }

    async fn mtu(&self, target: u16) -> Result<u16, TransportError> {
        let reply = self.call(wire::mtu(None, self.token, target)).await?;
        lenient::mtu(&reply).ok_or_else(rejected)
    }

    async fn write(
        &self,
        characteristic: Uuid,
        data: &[u8],
        kind: WriteKind,
    ) -> Result<(), TransportError> {
        if data.len() > MAX_PAYLOAD {
            return Err(TransportError::Io(std::io::Error::from(
                std::io::ErrorKind::InvalidInput,
            )));
        }
        let with_response = kind == WriteKind::WithResponse;
        let request = wire::write(None, self.token, characteristic, data, with_response);
        self.call_unit(request).await
    }

    async fn read(&self, characteristic: Uuid) -> Result<Vec<u8>, TransportError> {
        let request = wire::on_characteristic(op::READ, None, self.token, characteristic);
        let reply = self.call(request).await?;
        lenient::read_value(&reply).ok_or_else(rejected)
    }

    async fn request_high_priority(&self) -> Result<(), TransportError> {
        let reply = self.call_simple(op::HIGH_PRIORITY).await?;
        reply.is_object().then_some(()).ok_or_else(rejected)
    }

    fn notifications(&self) -> BoxStream<'static, Vec<u8>> {
        let taken = self
            .notifications
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match taken {
            Some(receiver) => futures_util::stream::unfold(receiver, |mut receiver| async move {
                receiver.recv().await.map(|packet| (packet, receiver))
            })
            .boxed(),
            None => futures_util::stream::empty().boxed(),
        }
    }

    fn disconnect_events(&self) -> BoxStream<'static, ()> {
        let mut down = self.down.clone();
        // One event when the link goes down (a closed signal counts as down), then the end.
        futures_util::stream::once(async move {
            let _ = down.wait_for(|gone| *gone).await;
        })
        .boxed()
    }

    async fn disconnect(&self) -> Result<(), TransportError> {
        let result = self
            .call_simple(op::DISCONNECT)
            .await
            .and_then(|reply| reply.is_object().then_some(()).ok_or_else(rejected));
        // Down for Rust whatever the native answer was: the token is never routed again. If the
        // native side did not confirm, it is told once more, so the link does not stay open.
        end(self.token);
        if result.is_err() {
            self.host.tell(&disconnect(self.token));
        }
        result
    }
}

/// The C entry the native host calls for a notification or indication of connection `connection`.
///
/// A packet for a token that is not live, or longer than [`MAX_PAYLOAD`], is dropped; so is one
/// that arrives while `NOTIFY_QUEUE` packets wait. Nothing here blocks.
///
/// # Safety
///
/// `data` must be null with `len` zero, or point at `len` readable bytes for the call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_host_notify(connection: u64, data: *const u8, len: usize) {
    if data.is_null() || len == 0 || len > MAX_PAYLOAD {
        return;
    }
    // SAFETY: the caller promises `len` readable bytes at `data` for this call, and `len` was
    // just bounded.
    let packet = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    deliver(connection, packet);
}

/// Queues `packet` for the live link `connection`; anything else is dropped. Never blocks.
fn deliver(connection: u64, packet: Vec<u8>) {
    if let Some(link) = links().get(&connection).filter(|link| link.live) {
        let _ = link.notify.try_send(packet);
    }
}

/// A notification of `connection` from the Kotlin host (`android.rs`): `length` is the Java
/// array's length and `copy` reads that many bytes out of it.
///
/// The same rules as [`reyin_host_notify`], checked before a byte is copied: a length that is
/// negative, zero or over [`MAX_PAYLOAD`], or a token that is not live, drops the packet unread.
/// A copy that fails delivers nothing.
#[cfg(any(target_os = "android", test))]
pub(crate) fn take_notification(
    connection: u64,
    length: i32,
    copy: impl FnOnce(usize) -> Option<Vec<u8>>,
) {
    let Some(length) = crate::bridge::copy_length(length, MAX_PAYLOAD).filter(|&n| n > 0) else {
        return;
    };
    if !is_live(connection) {
        return;
    }
    if let Some(packet) = copy(length) {
        deliver(connection, packet);
    }
}

/// The C entry the native host calls when the link of `connection` went down on its own. An
/// unknown or already ended token is ignored.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn reyin_host_disconnected(connection: u64) {
    end(connection);
}

#[cfg(test)]
#[allow(unsafe_code, clippy::unwrap_used)]
mod tests;
