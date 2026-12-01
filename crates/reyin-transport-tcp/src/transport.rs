use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use reyin_model::transport::{DeviceAddress, LinkState, Transport, TransportError, TransportInfo};
use tokio::sync::watch;

use crate::core::TransportCore;

/// An open TCP link to one network printer.
///
/// Instances are created by [`TcpProvider`](crate::TcpProvider). All operations are
/// serialized internally; a printer-initiated socket close is recovered by a
/// transparent reconnect on the next write.
pub struct TcpTransport {
    info: TransportInfo,
    core: Arc<TransportCore>,
}

impl TcpTransport {
    pub(crate) fn new(address: DeviceAddress, core: Arc<TransportCore>) -> Self {
        Self {
            info: TransportInfo {
                address,
                mtu: None,
                bidirectional: true,
            },
            core,
        }
    }
}

#[async_trait]
impl Transport for TcpTransport {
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

    fn link_state(&self) -> watch::Receiver<LinkState> {
        self.core.link_state()
    }

    async fn close(&self) -> Result<(), TransportError> {
        self.core.close().await
    }
}
