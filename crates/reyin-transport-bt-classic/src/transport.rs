//! The [`Transport`] implementation handed to `reyin-core`.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use reyin_model::transport::{LinkState, Transport, TransportError, TransportInfo};

use crate::core::TransportCore;

/// An open Bluetooth Classic link to one printer.
pub struct BtClassicTransport {
    info: TransportInfo,
    core: Arc<TransportCore>,
}

impl BtClassicTransport {
    pub(crate) fn new(info: TransportInfo, core: Arc<TransportCore>) -> Self {
        Self { info, core }
    }
}

#[async_trait]
impl Transport for BtClassicTransport {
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

    fn link_state(&self) -> tokio::sync::watch::Receiver<LinkState> {
        self.core.link_state()
    }

    async fn close(&self) -> Result<(), TransportError> {
        self.core.close().await
    }
}
