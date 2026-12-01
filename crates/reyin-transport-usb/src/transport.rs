use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use reyin_model::transport::{
    DeviceAddress, LinkState, PortStatus, Transport, TransportError, TransportInfo,
};
use tokio::{sync::watch, task::JoinHandle};

use crate::core::TransportCore;

/// An open USB printer link.
///
/// Instances are created by [`UsbProvider`](crate::UsbProvider). Writes and control
/// operations are serialized internally; each write may queue two bulk transfers.
pub struct UsbTransport {
    info: TransportInfo,
    core: Arc<TransportCore>,
    disconnect_watch: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl UsbTransport {
    pub(crate) fn new(
        address: DeviceAddress,
        chunk_bytes: usize,
        bidirectional: bool,
        core: Arc<TransportCore>,
        disconnect_watch: Option<JoinHandle<()>>,
    ) -> Self {
        Self {
            info: TransportInfo {
                address,
                mtu: Some(chunk_bytes),
                bidirectional,
            },
            core,
            disconnect_watch: std::sync::Mutex::new(disconnect_watch),
        }
    }
}

#[async_trait]
impl Transport for UsbTransport {
    fn info(&self) -> &TransportInfo {
        &self.info
    }

    async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
        self.core.write_all(buf).await
    }

    async fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
        self.core.read(buf, timeout).await
    }

    async fn soft_reset(&self) -> Result<(), TransportError> {
        self.core.soft_reset().await
    }

    async fn port_status(&self) -> Result<Option<PortStatus>, TransportError> {
        match self.core.port_status().await {
            Ok(status) => Ok(Some(status)),
            Err(TransportError::Unsupported) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn link_state(&self) -> watch::Receiver<LinkState> {
        self.core.link_state()
    }

    async fn close(&self) -> Result<(), TransportError> {
        if let Some(watcher) = self
            .disconnect_watch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            watcher.abort();
        }
        self.core.close().await
    }
}

impl Drop for UsbTransport {
    fn drop(&mut self) {
        if let Some(watcher) = self
            .disconnect_watch
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            watcher.abort();
        }
    }
}
