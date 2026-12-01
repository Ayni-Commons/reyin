//! `TransportProvider` for simulated devices.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use reyin_model::device::TransportTuning;
use reyin_model::transport::{
    DeviceAddress, DeviceEvent, DiscoveredDevice, LinkState, Transport, TransportError,
    TransportInfo, TransportKind, TransportProvider,
};
use tokio::sync::broadcast;

use crate::device::SimDevice;

/// Plug events buffered per watcher before the oldest are dropped.
pub const WATCH_CAPACITY: usize = 1024;

/// Provides simulated devices as `TransportKind::Sim`. Needs no runtime of its own.
#[derive(Clone)]
pub struct SimProvider {
    devices: Arc<Mutex<Vec<SimDevice>>>,
    events: broadcast::Sender<DeviceEvent>,
}

impl Default for SimProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl SimProvider {
    /// An empty provider.
    pub fn new() -> Self {
        Self {
            devices: Arc::default(),
            events: broadcast::channel(WATCH_CAPACITY).0,
        }
    }

    /// Add a device; it is plugged in immediately. Returns `false` (and adds nothing) if a
    /// device with the same serial is already present, since addresses derive from it.
    pub fn add(&self, device: SimDevice) -> bool {
        let mut devices = self.devices.lock().unwrap_or_else(PoisonError::into_inner);
        if devices.iter().any(|d| d.serial() == device.serial()) {
            return false;
        }
        device.add_watcher(self.events.clone());
        let _ = self.events.send(DeviceEvent::Added(device.discovered()));
        devices.push(device);
        true
    }

    fn find(&self, address: &str) -> Option<SimDevice> {
        self.devices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|d| d.address() == address)
            .cloned()
    }
}

/// Stream of plug events. Events sent before it was created are not replayed. If more
/// than [`WATCH_CAPACITY`] events pile up unread, the oldest are skipped.
pub struct WatchStream {
    rx: Option<broadcast::Receiver<DeviceEvent>>,
    next: Option<Pin<Box<RecvFuture>>>,
}

type RecvFuture =
    dyn Future<Output = (Option<DeviceEvent>, broadcast::Receiver<DeviceEvent>)> + Send;

impl futures_core::Stream for WatchStream {
    type Item = DeviceEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<DeviceEvent>> {
        if self.next.is_none() {
            let Some(mut rx) = self.rx.take() else {
                return Poll::Ready(None);
            };
            self.next = Some(Box::pin(async move {
                loop {
                    match rx.recv().await {
                        Ok(ev) => return (Some(ev), rx),
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return (None, rx),
                    }
                }
            }));
        }
        let Some(fut) = self.next.as_mut() else {
            return Poll::Ready(None);
        };
        match fut.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready((ev, rx)) => {
                self.next = None;
                if ev.is_some() {
                    self.rx = Some(rx);
                }
                Poll::Ready(ev)
            }
        }
    }
}

#[async_trait::async_trait]
impl TransportProvider for SimProvider {
    fn kind(&self) -> TransportKind {
        TransportKind::Sim
    }

    async fn discover(&self, _timeout: Duration) -> Result<Vec<DiscoveredDevice>, TransportError> {
        let devs = self
            .devices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Ok(devs
            .iter()
            .filter(|d| d.is_plugged())
            .map(SimDevice::discovered)
            .collect())
    }

    fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
        Box::pin(WatchStream {
            rx: Some(self.events.subscribe()),
            next: None,
        })
    }

    async fn open(
        &self,
        addr: &DeviceAddress,
        _tuning: &TransportTuning,
    ) -> Result<Box<dyn Transport>, TransportError> {
        if addr.kind != TransportKind::Sim {
            return Err(TransportError::Unsupported);
        }
        let dev = self.find(&addr.address).ok_or(TransportError::Gone)?;
        let link = {
            let s = dev.lock();
            if !s.plugged {
                return Err(TransportError::Gone);
            }
            s.link.subscribe()
        };
        Ok(Box::new(SimTransport {
            info: TransportInfo {
                address: addr.clone(),
                mtu: None,
                bidirectional: true,
            },
            dev,
            link,
        }))
    }
}

/// An open link to a simulated device.
pub struct SimTransport {
    info: TransportInfo,
    dev: SimDevice,
    /// Link state for this link's address; after a replug on a new port it stays Down.
    link: tokio::sync::watch::Receiver<LinkState>,
}

impl SimTransport {
    /// Whether the device is still reachable at this link's address.
    fn current(&self) -> bool {
        self.dev.address() == self.info.address.address
    }
}

#[async_trait::async_trait]
impl Transport for SimTransport {
    fn info(&self) -> &TransportInfo {
        &self.info
    }

    async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
        if !self.current() {
            return Err(TransportError::Gone);
        }
        self.dev.receive(buf).await
    }

    async fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if !self.current() {
                return Err(TransportError::Gone);
            }
            {
                let mut s = self.dev.lock();
                if !s.plugged {
                    return Err(TransportError::Gone);
                }
                if !s.replies.is_empty() || buf.is_empty() {
                    let n = buf.len().min(s.replies.len());
                    for (slot, b) in buf.iter_mut().zip(s.replies.drain(..n)) {
                        *slot = b;
                    }
                    return Ok(n);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(0);
            }
            // Polling keeps the simulator free of extra wake-up plumbing; with a paused
            // test clock this costs no wall time.
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn soft_reset(&self) -> Result<(), TransportError> {
        Ok(())
    }

    fn link_state(&self) -> tokio::sync::watch::Receiver<LinkState> {
        self.link.clone()
    }

    async fn close(&self) -> Result<(), TransportError> {
        Ok(())
    }
}
