//! [`BleTransport`]: the [`reyin_model::transport::Transport`] implementation over a GATT link.

use std::sync::Arc;

use async_trait::async_trait;
use reyin_model::transport::{
    DeviceIds, LinkState, PortStatus, Transport, TransportError, TransportInfo,
};
use tokio::sync::watch;

use crate::core::BleCore;

/// An open BLE printer link.
///
/// Instances are created by [`BleProvider`](crate::BleProvider). Writes are serialized
/// internally and split into ATT-sized chunks paced per the profile; notification
/// payloads accumulate in a bounded 64 KiB ring buffer drained by [`Transport::read`].
pub struct BleTransport {
    info: TransportInfo,
    core: Arc<BleCore>,
    device_ids: DeviceIds,
}

impl BleTransport {
    pub(crate) fn new(info: TransportInfo, core: Arc<BleCore>, device_ids: DeviceIds) -> Self {
        Self {
            info,
            core,
            device_ids,
        }
    }

    /// Identifiers read from the device at open time.
    ///
    /// The serial number comes from the Device Information service when the device
    /// exposes a readable one; everything else is derived from discovery.
    pub fn device_ids(&self) -> &DeviceIds {
        &self.device_ids
    }
}

#[async_trait]
impl Transport for BleTransport {
    fn info(&self) -> &TransportInfo {
        &self.info
    }

    async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
        self.core.write_all(buf).await
    }

    async fn read(
        &self,
        buf: &mut [u8],
        timeout: std::time::Duration,
    ) -> Result<usize, TransportError> {
        self.core.read(buf, timeout).await
    }

    async fn soft_reset(&self) -> Result<(), TransportError> {
        // `soft_reset` may reconnect, which needs `Arc<BleCore>` to respawn the pump.
        Arc::clone(&self.core).soft_reset().await
    }

    async fn port_status(&self) -> Result<Option<PortStatus>, TransportError> {
        Ok(None)
    }

    fn link_state(&self) -> watch::Receiver<LinkState> {
        self.core.link_state()
    }

    async fn close(&self) -> Result<(), TransportError> {
        self.core.close().await
    }
}
