//! The transport core shared by every backend: ATT chunking with pacing and flow
//! control, the notification ring buffer, soft reset with reconnect, link state and close.
//!
//! Mirrors `reyin-transport-usb`'s core: operations serialize on the connection lock,
//! close is idempotent and raced operations observe [`TransportError::Gone`].

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt;
use reyin_model::{
    device::TransportTuning,
    transport::{LinkState, TransportError},
};
use tokio::{sync::Mutex, sync::Notify, sync::watch, task::JoinHandle, time::Instant};

use crate::backend::{BleBackend, BleConnection, GattService, WriteKind};
use crate::services::{Channel, select_channel};

/// Ring buffer capacity for notification payloads (64 KiB, per the crate specification).
pub(crate) const RING_CAPACITY: usize = 64 * 1024;
/// MTU target used when the profile does not set one.
pub(crate) const DEFAULT_MTU_TARGET: u16 = 185;
/// Pause between write-without-response chunks when the profile does not set one.
pub(crate) const DEFAULT_CHUNK_DELAY_MS: u16 = 10;
/// How long `open` and `soft_reset` allow for establishing a session.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a printer that did not answer the first connect is looked for before the one
/// retry. Some printers advertise only every 3 s or so, and a platform connects only to a
/// device it has seen lately; 12 s hears at least three advertisements of a 3 s printer and
/// one of a 10 s printer.
pub(crate) const FIND_SCAN: Duration = Duration::from_secs(12);

/// Connect to the saved identifier `device_id`, allowing at most [`CONNECT_TIMEOUT`].
async fn connect_once(
    backend: &Arc<dyn BleBackend>,
    device_id: &str,
) -> Result<Arc<dyn BleConnection>, TransportError> {
    tokio::time::timeout(CONNECT_TIMEOUT, backend.connect(device_id))
        .await
        .map_err(|_| TransportError::Timeout)?
}

/// Connect to the saved identifier `device_id`. A printer that is gone or silent on the first
/// try is often a slow advertiser the platform has not seen lately (a new adapter, an app
/// restart, a scan that forgot it): look for it over [`FIND_SCAN`] and, when it was heard,
/// try once more. Any other failure, and a printer the scan did not hear, ends here.
async fn connect_by_id(
    backend: &Arc<dyn BleBackend>,
    device_id: &str,
) -> Result<Arc<dyn BleConnection>, TransportError> {
    let error = match connect_once(backend, device_id).await {
        Err(error @ (TransportError::Gone | TransportError::Timeout)) => error,
        done => return done,
    };
    tracing::debug!(?error, "BLE connect missed the printer; looking for it");
    let heard = backend.scan(&[], FIND_SCAN).await?;
    if !heard.iter().any(|peripheral| peripheral.id == device_id) {
        return Err(error);
    }
    connect_once(backend, device_id).await
}

/// Per-link facts that change when the session is (re)established.
#[derive(Clone, Debug)]
pub(crate) struct LinkParams {
    pub(crate) channel: Channel,
    pub(crate) mtu_payload: usize,
    pub(crate) write_kind: WriteKind,
    pub(crate) chunk: usize,
}

/// Open a session: connect, discover, pick the channel, subscribe, negotiate the MTU.
/// Returns the discovered GATT table too, so the caller can read Device Information.
pub(crate) async fn establish(
    backend: &Arc<dyn BleBackend>,
    device_id: &str,
    transport_tuning: &TransportTuning,
) -> Result<(Arc<dyn BleConnection>, LinkParams, Vec<GattService>), TransportError> {
    let connection = connect_by_id(backend, device_id).await?;
    // A device that does not offer the profile's channel is refused before any byte is
    // written, and the link it opened is closed rather than left held.
    match prepare(&connection, transport_tuning).await {
        Ok((params, services)) => Ok((connection, params, services)),
        Err(error) => {
            let _ = connection.disconnect().await;
            Err(error)
        }
    }
}

/// Discover the GATT table of a fresh connection, check it offers the profile's channel,
/// subscribe and negotiate the MTU.
async fn prepare(
    connection: &Arc<dyn BleConnection>,
    transport_tuning: &TransportTuning,
) -> Result<(LinkParams, Vec<GattService>), TransportError> {
    let tuning = transport_tuning.ble.clone().unwrap_or_default();
    let services = connection.discover().await?;
    let channel = select_channel(&services, &tuning)?;
    if let Some(notify) = channel.notify {
        connection.subscribe(channel.service, notify).await?;
    }
    let mtu_payload = connection
        .mtu_payload(tuning.mtu_target.unwrap_or(DEFAULT_MTU_TARGET))
        .await?;
    let write_kind = {
        let properties = services
            .iter()
            .find(|service| service.uuid == channel.service)
            .and_then(|service| {
                service
                    .characteristics
                    .iter()
                    .find(|c| c.uuid == channel.write)
                    .map(|c| c.properties)
            });
        match properties {
            Some(properties)
                if properties.write_without_response
                    && (tuning.write_without_response || !properties.write) =>
            {
                WriteKind::WithoutResponse
            }
            _ => WriteKind::WithResponse,
        }
    };
    let tuned = transport_tuning
        .chunk_bytes
        .map(|bytes| usize::try_from(bytes).unwrap_or(usize::MAX));
    let chunk = tuned.unwrap_or(mtu_payload).min(mtu_payload).max(1);
    Ok((
        LinkParams {
            channel,
            mtu_payload,
            write_kind,
            chunk,
        },
        services,
    ))
}

/// The backend-independent BLE transport state.
pub(crate) struct BleCore {
    backend: Arc<dyn BleBackend>,
    device_id: String,
    tuning: TransportTuning,
    chunk_delay: Duration,
    connection: Mutex<Arc<dyn BleConnection>>,
    params: Mutex<LinkParams>,
    state: watch::Sender<LinkState>,
    closed: AtomicBool,
    close_completed: AtomicBool,
    ring: std::sync::Mutex<VecDeque<u8>>,
    ring_notify: Notify,
    pump: std::sync::Mutex<Option<JoinHandle<()>>>,
    pump_generation: AtomicU64,
    /// Serializes link-state transitions against the pump's disconnect-driven
    /// mark-down so the generation check and the state write are atomic (see
    /// [`BleCore::pump_mark_down`]).
    state_lock: std::sync::Mutex<()>,
}

impl BleCore {
    pub(crate) fn new(
        backend: Arc<dyn BleBackend>,
        device_id: String,
        tuning: TransportTuning,
        connection: Arc<dyn BleConnection>,
        params: LinkParams,
    ) -> Self {
        let ble_tuning = tuning.ble.clone().unwrap_or_default();
        let chunk_delay = if ble_tuning.chunk_delay_ms == 0 {
            DEFAULT_CHUNK_DELAY_MS
        } else {
            ble_tuning.chunk_delay_ms
        };
        let (state, _) = watch::channel(LinkState::Up);
        Self {
            backend,
            device_id,
            tuning,
            chunk_delay: Duration::from_millis(u64::from(chunk_delay)),
            connection: Mutex::new(connection),
            params: Mutex::new(params),
            state,
            closed: AtomicBool::new(false),
            close_completed: AtomicBool::new(false),
            ring: std::sync::Mutex::new(VecDeque::with_capacity(RING_CAPACITY.min(4096))),
            ring_notify: Notify::new(),
            pump: std::sync::Mutex::new(None),
            pump_generation: AtomicU64::new(0),
            state_lock: std::sync::Mutex::new(()),
        }
    }

    /// Spawn the notification pump for the current connection. Called by the owner of
    /// the [`Arc<BleCore>`] after construction and after every reconnect.
    pub(crate) fn start_pump(self: &Arc<Self>, connection: Arc<dyn BleConnection>) {
        let mut pump = self
            .pump
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(old) = pump.take() {
            old.abort();
        }
        let generation = self.pump_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let core = Arc::downgrade(self);
        let handle = tokio::spawn(async move {
            let mut notifications = connection.notifications();
            let mut disconnects = connection.disconnect_events();
            loop {
                tokio::select! {
                    item = notifications.next() => match item {
                        Some(data) => {
                            let Some(core) = core.upgrade() else {
                                break;
                            };
                            core.push_ring(data);
                        }
                        None => break,
                    },
                    _ = disconnects.next() => {
                        if let Some(core) = core.upgrade() {
                            core.pump_mark_down(generation);
                        }
                        break;
                    }
                }
            }
        });
        *pump = Some(handle);
    }

    /// Abort the running pump, if any, and bump the pump generation so that a
    /// disconnect event already in flight for the old connection cannot mark the
    /// link down afterwards. Called before reconnect declares the link `Up` and by
    /// `close`.
    fn retire_pump(&self) {
        let mut pump = self
            .pump
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(old) = pump.take() {
            old.abort();
        }
        self.pump_generation.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn link_state(&self) -> watch::Receiver<LinkState> {
        self.state.subscribe()
    }

    fn mark_down(&self) {
        self.state.send_replace(LinkState::Down);
    }

    /// Mark the link down on behalf of a pump task, unless that pump has since been
    /// retired by `soft_reset` or `close` (its generation no longer matches) — a
    /// disconnect event from a stale connection must not flip the fresh link down.
    /// The generation check and the state write happen under `state_lock`, and the
    /// reset path holds the same lock while retiring the pump and declaring the link
    /// up; without that mutual exclusion a stale pump could pass the check just
    /// before the reset bumps the generation and then mark the link down afterwards.
    fn pump_mark_down(&self, generation: u64) {
        let _guard = self
            .state_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.pump_generation.load(Ordering::Acquire) == generation {
            self.mark_down();
        }
    }

    fn ensure_open(&self) -> Result<(), TransportError> {
        if self.closed.load(Ordering::Acquire) {
            Err(TransportError::Gone)
        } else {
            Ok(())
        }
    }

    fn record_error(&self, error: &TransportError) {
        if matches!(error, TransportError::Gone) {
            self.mark_down();
        }
    }

    fn push_ring(&self, data: Vec<u8>) {
        let overflow = {
            let mut ring = self
                .ring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let room = RING_CAPACITY.saturating_sub(ring.len());
            let keep = data.len().min(room);
            ring.extend(&data[..keep]);
            data.len() - keep
        };
        if overflow > 0 {
            // Bounded buffer: drop the tail of an over-long notification rather than
            // growing without limit, and surface the loss.
            self.state.send_replace(LinkState::Degraded);
            tracing::warn!(dropped = overflow, "BLE notification ring buffer full");
        }
        self.ring_notify.notify_waiters();
    }

    pub(crate) async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
        self.ensure_open()?;
        if buf.is_empty() {
            return Ok(());
        }
        let _connection = self.connection.lock().await;
        self.ensure_open()?;
        let connection = _connection.clone();
        let params = self.params.lock().await.clone();
        // Best effort: a shorter connection interval helps bulk transfers.
        if let Err(error) = connection.set_high_priority().await {
            tracing::debug!(error = %error, "could not raise BLE connection priority");
        }
        let mut offset = 0;
        while offset < buf.len() {
            let end = offset.saturating_add(params.chunk).min(buf.len());
            let data = &buf[offset..end];
            let write = connection.write(
                params.channel.service,
                params.channel.write,
                data,
                params.write_kind,
            );
            let result = tokio::time::timeout(write_timeout(data.len()), write).await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    self.record_error(&error);
                    return Err(error);
                }
                Err(_) => return Err(TransportError::Timeout),
            }
            offset = end;
            // Pace unacknowledged writes; write-with-response is paced by the acks.
            if params.write_kind == WriteKind::WithoutResponse && end < buf.len() {
                tokio::time::sleep(self.chunk_delay).await;
            }
        }
        Ok(())
    }

    pub(crate) async fn read(
        &self,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, TransportError> {
        self.ensure_open()?;
        if buf.is_empty() {
            return Ok(0);
        }
        let deadline = Instant::now().checked_add(timeout);
        loop {
            // Register interest in ring notifications *before* draining the ring, and
            // keep the registration pinned across the await: `Notify` stores no permit
            // for `notify_waiters`, so a notification landing between the drain and the
            // first poll of a fresh `Notified` would be lost and `read` could report a
            // timeout with data already buffered.
            let notified = self.ring_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let drained = {
                let mut ring = self
                    .ring
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let n = ring.len().min(buf.len());
                for destination in &mut buf[..n] {
                    *destination = ring.pop_front().expect("length was checked");
                }
                n
            };
            if drained > 0 {
                return Ok(drained);
            }
            let Some(deadline) = deadline else {
                notified.await;
                continue;
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, notified).await.is_err() {
                return Ok(0);
            }
        }
    }

    pub(crate) async fn soft_reset(self: &Arc<Self>) -> Result<(), TransportError> {
        self.ensure_open()?;
        let mut connection = self.connection.lock().await;
        self.ensure_open()?;
        let params = self.params.lock().await.clone();
        let Some(notify) = params.channel.notify else {
            // Write-only link: nothing to resubscribe.
            return Ok(());
        };
        let reset = async {
            if connection
                .unsubscribe(params.channel.service, notify)
                .await
                .is_ok()
                && connection
                    .subscribe(params.channel.service, notify)
                    .await
                    .is_ok()
            {
                return Ok(());
            }
            // Unsubscribe/resubscribe failed: disconnect and reconnect.
            let _ = connection.disconnect().await;
            let (reconnected, new_params, _) =
                establish(&self.backend, &self.device_id, &self.tuning).await?;
            *connection = reconnected.clone();
            *self.params.lock().await = new_params.clone();
            // Retire the stale pump (and invalidate its generation) before declaring
            // the link up, so a disconnect event from the old connection racing this
            // reset cannot flip the fresh link back to Down. Both steps hold
            // `state_lock`, which `pump_mark_down` also takes, so the stale pump's
            // check-and-write and this retire-and-UP are mutually ordered.
            let _guard = self
                .state_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.retire_pump();
            self.state.send_replace(LinkState::Up);
            self.start_pump(reconnected);
            Ok(())
        };
        let result: Result<(), TransportError> = reset.await;
        if let Err(error) = &result {
            self.record_error(error);
        }
        result
    }

    pub(crate) async fn close(&self) -> Result<(), TransportError> {
        if self.close_completed.load(Ordering::Acquire) {
            return Ok(());
        }
        self.closed.store(true, Ordering::Release);
        self.retire_pump();
        let connection = self.connection.lock().await;
        if self.close_completed.load(Ordering::Acquire) {
            return Ok(());
        }
        let result = connection.disconnect().await;
        if result.is_ok() {
            self.close_completed.store(true, Ordering::Release);
        }
        self.mark_down();
        result
    }
}

/// Per-chunk write deadline: 5 s plus 1 s per started KiB (same policy as USB).
pub(crate) fn write_timeout(len: usize) -> Duration {
    Duration::from_secs(5).saturating_add(Duration::from_secs(len.div_ceil(1024) as u64))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use reyin_model::{
        device::BleTuning,
        transport::{DeviceAddress, DiscoveredDevice, TransportKind, TransportProvider},
    };
    use uuid::Uuid;

    use super::*;
    use crate::backend::{GattCharacteristic, GattProperties, GattService};
    use crate::mock::{MockBackend, MockDeviceSpec};

    const NORDIC: Uuid = Uuid::from_u128(0x6e400001b5a3f393e0a9e50e24dcca9e);
    const NORDIC_WRITE: Uuid = Uuid::from_u128(0x6e400002b5a3f393e0a9e50e24dcca9e);
    const NORDIC_NOTIFY: Uuid = Uuid::from_u128(0x6e400003b5a3f393e0a9e50e24dcca9e);

    fn gatt() -> Vec<GattService> {
        vec![GattService {
            uuid: NORDIC,
            characteristics: vec![
                GattCharacteristic {
                    uuid: NORDIC_WRITE,
                    properties: GattProperties {
                        write: true,
                        write_without_response: true,
                        ..GattProperties::default()
                    },
                },
                GattCharacteristic {
                    uuid: NORDIC_NOTIFY,
                    properties: GattProperties {
                        notify: true,
                        ..GattProperties::default()
                    },
                },
            ],
        }]
    }

    fn spec(id: &str) -> MockDeviceSpec {
        let mut spec = MockDeviceSpec::new(id, gatt());
        spec.advertised_services = vec![NORDIC];
        spec.name = Some("mock printer".to_string());
        spec
    }

    fn transport_tuning(ble: BleTuning) -> TransportTuning {
        TransportTuning {
            ble: Some(ble),
            ..TransportTuning::default()
        }
    }

    async fn build_core(
        mock: MockBackend,
        id: &str,
        tuning: TransportTuning,
    ) -> (Arc<BleCore>, Arc<dyn BleBackend>) {
        let backend: Arc<dyn BleBackend> = Arc::new(mock);
        let (connection, params, _) = establish(&backend, id, &tuning).await.unwrap();
        let core = Arc::new(BleCore::new(
            backend.clone(),
            id.to_string(),
            tuning,
            connection,
            params,
        ));
        core.start_pump(core_connection(&core).await);
        (core, backend)
    }

    /// Build an open core against a fresh single-device mock backend.
    async fn open(ble: BleTuning) -> (Arc<BleCore>, MockBackend, DeviceAddress) {
        let mock = MockBackend::new(vec![spec("printer-1")]);
        let (core, _) = build_core(mock.clone(), "printer-1", transport_tuning(ble)).await;
        let address = DeviceAddress {
            kind: TransportKind::Ble,
            address: "printer-1".to_string(),
        };
        (core, mock, address)
    }

    async fn core_connection(core: &Arc<BleCore>) -> Arc<dyn BleConnection> {
        core.connection.lock().await.clone()
    }

    #[tokio::test]
    async fn write_all_chunks_at_mtu_and_paces_without_response() {
        let tuning = BleTuning {
            write_without_response: true,
            chunk_delay_ms: 5,
            ..BleTuning::default()
        };
        let (core, backend, _) = open(tuning).await;
        let payload: Vec<u8> = (0..=u8::MAX).cycle().take(500).collect();
        core.write_all(&payload).await.unwrap();
        let writes = backend.recorded_writes("printer-1");
        let total: usize = writes.iter().map(|write| write.data.len()).sum();
        assert_eq!(total, 500);
        assert!(
            writes
                .iter()
                .all(|write| write.kind == WriteKind::WithoutResponse)
        );
        // Default mock MTU 185 → payload 182.
        assert!(writes.iter().all(|write| write.data.len() <= 182));
        assert!(writes.len() > 1);
        assert!(
            writes
                .iter()
                .all(|write| write.characteristic == NORDIC_WRITE)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn pacing_waits_chunk_delay_between_chunks() {
        let tuning = BleTuning {
            write_without_response: true,
            chunk_delay_ms: 10,
            ..BleTuning::default()
        };
        let (core, backend, _) = open(tuning).await;
        let start = Instant::now();
        core.write_all(&vec![0; 182 * 3]).await.unwrap();
        // Two inter-chunk delays for three chunks.
        assert!(start.elapsed() >= Duration::from_millis(20));
        assert_eq!(backend.recorded_writes("printer-1").len(), 3);
    }

    async fn wait_for(mut condition: impl FnMut() -> bool) {
        for _ in 0..400 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(condition(), "condition was not met in time");
    }

    #[tokio::test]
    async fn flow_control_window_blocks_until_host_completes() {
        let mock = MockBackend::new(vec![{
            let mut spec = spec("printer-1");
            spec.write_window = 1;
            spec
        }]);
        let (core, _) = build_core(
            mock.clone(),
            "printer-1",
            transport_tuning(BleTuning {
                write_without_response: true,
                ..BleTuning::default()
            }),
        )
        .await;
        let writer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.write_all(&vec![1; 182 * 3]).await })
        };
        // The window holds the second chunk until the host completes the first.
        wait_for(|| mock.recorded_writes("printer-1").len() == 1).await;
        assert_eq!(mock.recorded_writes("printer-1").len(), 1);
        mock.complete_writes("printer-1", 1);
        wait_for(|| mock.recorded_writes("printer-1").len() == 2).await;
        mock.complete_writes("printer-1", 2);
        writer.await.unwrap().unwrap();
        assert_eq!(mock.recorded_writes("printer-1").len(), 3);
    }

    #[tokio::test]
    async fn notifications_land_in_ring_buffer_and_read_drains() {
        let (core, backend, _) = open(BleTuning::default()).await;
        backend.inject_notification("printer-1", b"reply-1".to_vec());
        let mut buf = [0; 16];
        let n = core.read(&mut buf, Duration::from_secs(1)).await.unwrap();
        assert_eq!(&buf[..n], b"reply-1");
    }

    #[tokio::test]
    async fn read_times_out_with_zero_and_preserves_overflow() {
        let (core, backend, _) = open(BleTuning::default()).await;
        assert_eq!(
            core.read(&mut [0; 4], Duration::from_millis(20))
                .await
                .unwrap(),
            0
        );
        let big: Vec<u8> = (0..100).map(|i| i as u8).collect();
        backend.inject_notification("printer-1", big.clone());
        tokio::task::yield_now().await;
        let mut first = [0; 10];
        assert_eq!(
            core.read(&mut first, Duration::from_secs(1)).await.unwrap(),
            10
        );
        assert_eq!(&first, &big[..10]);
        let mut second = [0; 90];
        assert_eq!(
            core.read(&mut second, Duration::from_secs(1))
                .await
                .unwrap(),
            90
        );
        assert_eq!(&second, &big[10..]);
    }

    #[tokio::test]
    async fn ring_buffer_bounds_at_64_kib() {
        let (core, backend, _) = open(BleTuning::default()).await;
        let chunk = vec![7; 4096];
        for _ in 0..20 {
            backend.inject_notification("printer-1", chunk.clone());
        }
        tokio::task::yield_now().await;
        assert_eq!(*core.state.borrow(), LinkState::Degraded);
        let mut total = 0;
        let mut buf = [0; 8192];
        loop {
            let n = core
                .read(&mut buf, Duration::from_millis(50))
                .await
                .unwrap();
            total += n;
            if n == 0 {
                break;
            }
        }
        assert_eq!(total, RING_CAPACITY);
    }

    #[tokio::test]
    async fn soft_reset_resubscribes() {
        let (core, backend, _) = open(BleTuning::default()).await;
        Arc::clone(&core).soft_reset().await.unwrap();
        assert_eq!(backend.subscribers("printer-1"), vec![NORDIC_NOTIFY]);
    }

    #[tokio::test]
    async fn disconnect_event_marks_link_down() {
        let (core, backend, _) = open(BleTuning::default()).await;
        backend.drop_link("printer-1");
        tokio::time::timeout(Duration::from_secs(1), async {
            while *core.link_state().borrow_and_update() != LinkState::Down {
                core.link_state().changed().await.unwrap();
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn gone_write_marks_down_and_close_is_idempotent() {
        let (core, backend, _) = open(BleTuning::default()).await;
        backend.drop_link("printer-1");
        tokio::task::yield_now().await;
        assert!(matches!(
            core.write_all(b"x").await,
            Err(TransportError::Gone)
        ));
        assert_eq!(*core.link_state().borrow(), LinkState::Down);
        core.close().await.unwrap();
        core.close().await.unwrap();
        assert!(matches!(
            core.write_all(b"x").await,
            Err(TransportError::Gone)
        ));
    }

    #[tokio::test]
    async fn write_and_close_race_returns_gone() {
        let (core, _backend, _) = open(BleTuning::default()).await;
        let _guard = core.connection.lock().await;
        let writer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.write_all(b"payload").await })
        };
        tokio::task::yield_now().await;
        let closer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.close().await })
        };
        tokio::task::yield_now().await;
        drop(_guard);
        assert!(matches!(writer.await.unwrap(), Err(TransportError::Gone)));
        closer.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn timeout_error_is_returned() {
        // A backend that never completes writes: use a window of 0 so the write blocks.
        let mock = MockBackend::new(vec![{
            let mut spec = spec("printer-1");
            spec.write_window = 0;
            spec
        }]);
        let (core, _) = build_core(
            mock,
            "printer-1",
            transport_tuning(BleTuning {
                write_without_response: true,
                ..BleTuning::default()
            }),
        )
        .await;
        let started = Instant::now();
        assert!(matches!(
            core.write_all(b"abc").await,
            Err(TransportError::Timeout)
        ));
        assert!(started.elapsed() >= Duration::from_secs(5));
    }

    #[test]
    fn write_timeout_scales_with_chunk_size() {
        assert_eq!(write_timeout(0), Duration::from_secs(5));
        assert_eq!(write_timeout(1), Duration::from_secs(6));
        assert_eq!(write_timeout(1024), Duration::from_secs(6));
        assert_eq!(write_timeout(1025), Duration::from_secs(7));
        assert_eq!(write_timeout(16 * 1024), Duration::from_secs(21));
    }

    #[tokio::test]
    async fn mock_provider_end_to_end() {
        let backend = Arc::new(MockBackend::new(vec![spec("printer-1")]));
        let provider = crate::BleProvider::with_backend(backend.clone());
        assert_eq!(provider.kind(), TransportKind::Ble);
        let found: Vec<DiscoveredDevice> =
            provider.discover(Duration::from_millis(1)).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].address.address, "ble:printer-1");
        assert_eq!(found[0].ids.bt_name.as_deref(), Some("mock printer"));
        let transport = provider
            .open(&found[0].address, &Default::default())
            .await
            .unwrap();
        assert_eq!(transport.info().mtu, Some(182));
        assert!(transport.info().bidirectional);
        transport.write_all(b"hello").await.unwrap();
        let writes = backend.recorded_writes("printer-1");
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].data, b"hello");
        transport.close().await.unwrap();
    }

    #[tokio::test]
    async fn reconnect_after_link_loss_reopens_notifications() {
        let mock = MockBackend::new(vec![spec("printer-1")]);
        let (core, _) = build_core(
            mock.clone(),
            "printer-1",
            transport_tuning(BleTuning::default()),
        )
        .await;
        mock.drop_link("printer-1");
        tokio::time::timeout(Duration::from_secs(1), async {
            while *core.link_state().borrow_and_update() != LinkState::Down {
                core.link_state().changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        // Unsubscribe fails on the dead link → reconnect path.
        Arc::clone(&core).soft_reset().await.unwrap();
        assert!(mock.is_connected("printer-1"));
        mock.inject_notification("printer-1", b"after-reset".to_vec());
        let mut buf = [0; 16];
        let n = core.read(&mut buf, Duration::from_secs(1)).await.unwrap();
        assert_eq!(&buf[..n], b"after-reset");
    }

    // A single notification pushed from another thread must never be missed by an
    // in-flight `read`: interest is registered before the ring is drained, so a push
    // landing between the drain and the wait still wakes the reader. Runs on a
    // multi-thread runtime so the push can actually interleave with the read loop.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_never_misses_a_notification_racing_the_ring_drain() {
        let (core, backend, _) = open(BleTuning::default()).await;
        for counter in 0..1_000u32 {
            let payload = counter.to_le_bytes();
            let pusher = tokio::task::spawn_blocking({
                let backend = backend.clone();
                move || {
                    std::thread::yield_now();
                    backend.inject_notification("printer-1", payload.to_vec());
                }
            });
            let mut buf = [0u8; 4];
            let n = core.read(&mut buf, Duration::from_secs(2)).await.unwrap();
            assert_eq!(n, 4, "read lost a notification at iteration {counter}");
            assert_eq!(buf, payload);
            pusher.await.unwrap();
        }
    }

    // Deterministic half of the soft-reset race: a pump whose generation has been
    // retired (reset or close) must not be able to mark the link down, while the
    // current generation still reports link loss.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retired_pump_generation_cannot_mark_link_down() {
        let (core, _backend, _) = open(BleTuning::default()).await;
        let stale = core.pump_generation.load(Ordering::Acquire);
        core.retire_pump();
        core.state.send_replace(LinkState::Up);
        // A disconnect event from the retired pump landing now must be ignored.
        core.pump_mark_down(stale);
        assert_eq!(*core.state.borrow(), LinkState::Up);
        // The current generation still reports link loss.
        let current = core.pump_generation.load(Ordering::Acquire);
        core.pump_mark_down(current);
        assert_eq!(*core.state.borrow(), LinkState::Down);
    }

    // End-to-end half of the soft-reset race: repeated link losses raced with
    // reconnecting resets on a multi-thread runtime must always leave the link Up.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn soft_reset_under_disconnect_race_ends_up() {
        let mock = MockBackend::new(vec![spec("printer-1")]);
        let (core, _) = build_core(
            mock.clone(),
            "printer-1",
            transport_tuning(BleTuning::default()),
        )
        .await;
        for attempt in 0..100 {
            mock.drop_link("printer-1");
            Arc::clone(&core).soft_reset().await.unwrap();
            assert_eq!(
                *core.state.borrow(),
                LinkState::Up,
                "stale pump marked the fresh link down at attempt {attempt}"
            );
        }
    }
}
